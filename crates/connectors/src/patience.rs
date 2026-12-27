//! Whose fault it is when a message cannot be read: its own, or that of the server, which gives none
//! at the moment. A good message that is named as unreadable stays behind, and a bad one that is
//! taken for an outage holds back all the others.

use std::{collections::HashSet, pin::pin, time::Duration};

use emaigrator_core::{ErrorClass, MailError};
use futures_core::Stream;
use futures_util::StreamExt as _;

/// How long a listing waits before it asks again after a fault that passes. The runner begins the
/// whole folder anew after an error, so the source repeats first (CONTRACTS, section 6).
#[derive(Clone, Copy, Debug)]
pub struct Waits {
    /// For each request.
    pub again: [Duration; 3],
    /// For the last look at a message that could not be read.
    pub last: [Duration; 2],
    /// Without a good answer for this long, or for three waits that the server names, a listing of
    /// Gmail ends.
    pub away: Duration,
}

impl Default for Waits {
    fn default() -> Self {
        let seconds = Duration::from_secs;
        Self {
            again: [seconds(5), seconds(30), seconds(120)],
            last: [seconds(2), seconds(10)],
            away: Duration::from_mins(15),
        }
    }
}

/// So many messages wait for an answer about the server.
pub(crate) const HELD: usize = 5;
/// So many bad ones are proof enough that a mailbox has bad ones: the next ones cost one short wait.
pub(crate) const PROVEN: usize = 5;
/// So many other messages are asked, and of them so many of the same folder first.
pub(crate) const OTHERS: usize = 10;
pub(crate) const HERE: usize = 5;

/// A message that could not be read. Nobody hears of it before it is clear whose fault that is.
pub(crate) struct Held<T, K> {
    pub what: T,
    /// The requests that failed for it.
    pub asks: Vec<K>,
    pub error: MailError,
}

/// The last message that was read well, and the requests that gave it.
#[derive(Clone)]
pub(crate) struct Given<K> {
    pub id: String,
    pub asks: Vec<K>,
}

/// What the listings of one session know about its messages.
pub(crate) struct Known<K> {
    pub given: Option<Given<K>>,
    /// Those that are bad themselves.
    pub bad: HashSet<String>,
}

impl<K> Default for Known<K> {
    fn default() -> Self {
        Self {
            given: None,
            bad: HashSet::new(),
        }
    }
}

/// Its own fault or one of the server.
pub(crate) fn is_doubt(error: &MailError) -> bool {
    matches!(
        error.class,
        ErrorClass::Rejected | ErrorClass::Transient { .. }
    )
}

/// All requests that failed for one of them.
pub(crate) fn failed<T, K: Copy + PartialEq>(held: &[Held<T, K>]) -> Vec<K> {
    let mut asks = Vec::new();
    for ask in held.iter().flat_map(|held| &held.asks) {
        if !asks.contains(ask) {
            asks.push(*ask);
        }
    }
    asks
}

pub(crate) enum Others {
    /// This one was read by all the requests.
    Good(String),
    /// None of them, and there is no other one.
    Left,
    /// None of [`OTHERS`], or not even one that was read before.
    Away,
}

/// Asks other messages by the requests that failed. `Err`: the listing must end, whoever is to blame.
pub(crate) async fn ask_others<K, F>(
    others: impl Stream<Item = String>,
    asks: &[K],
    given: Option<&Given<K>>,
    ask: impl Fn(K, String) -> F,
) -> Result<Others, MailError>
where
    K: Copy + PartialEq,
    F: Future<Output = Result<(), MailError>>,
{
    let mut others = pin!(others);
    let (mut asked, mut has_failed, mut has_changed) = (HashSet::new(), false, false);
    'next: while asked.len() < OTHERS {
        let Some(id) = others.next().await else {
            break;
        };
        if !asked.insert(id.clone()) {
            continue;
        }
        for request in asks {
            match ask(*request, id.clone()).await {
                Ok(()) => {}
                Err(error) if is_doubt(&error) => {
                    has_failed = true;
                    has_changed |=
                        given.is_some_and(|given| given.id == id && given.asks.contains(request));
                    continue 'next;
                }
                // It was deleted. That says nothing about the others.
                Err(error) if error.class == ErrorClass::Gone => continue 'next,
                Err(error) => return Err(error),
            }
        }
        return Ok(Others::Good(id));
    }
    let is_away = has_changed || has_failed && asked.len() == OTHERS;
    Ok(if is_away { Others::Away } else { Others::Left })
}
