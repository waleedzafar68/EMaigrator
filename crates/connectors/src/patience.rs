//! Whose fault it is when a message cannot be read: its own, or that of the server, which gives none
//! at the moment. A good message that is named as unreadable stays behind, and a bad one that is
//! taken for an outage holds back all the others.
//!
//! Known limits:
//! - A mailbox in which fewer than [`OTHERS`] other messages can be asked: when one kind of request is away for longer than
//!   the waits, or refused for longer than half a minute, good messages are named as unreadable. One that was read before
//!   prevents that, but only in the same session, so for one claim of the runner.
//! - More bad messages than [`OTHERS`] at every place where the source asks: the listing ends, each time.
//! - A mailbox that has only old mail without a header line and without a Message-ID, 15 or more: it counts as away, too. One
//!   good message in it is enough, and then each of them is named.
//! - After [`PROVEN`] bad ones each one still costs about 18 seconds. 10,000 of them need two days for each listing.
//! - After [`PROVEN`] bad ones a break of more than about three minutes ends the listing, and the next claim begins it anew.
//! - A server that takes each request and never answers holds the claim about two hours longer: up to 21 requests of two
//!   minutes each, three times.

use std::{collections::HashSet, pin::pin, time::Duration};

use emaigrator_core::{ErrorClass, MailError};
use futures_core::Stream;
use futures_util::StreamExt as _;
use tokio::time::sleep;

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

impl Waits {
    /// When no other message can be asked, only time shows whether a refusal passes.
    pub(crate) async fn alone(&self) {
        sleep(self.again[1]).await;
    }
}

/// So many messages wait for an answer about the server.
pub(crate) const HELD: usize = 5;
/// So many bad ones are proof enough that a mailbox has bad ones: the next ones cost one short wait.
const PROVEN: usize = 5;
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

impl<K> Known<K> {
    pub(crate) fn has_proof(&self) -> bool {
        self.bad.len() >= PROVEN
    }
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

/// Asks whether the server is there. With proof the held messages waited for seconds only, so it is asked again after the
/// longer waits. Else a break of half a minute would end the listing.
pub(crate) async fn is_there<F>(
    waits: &Waits,
    has_proof: bool,
    ask: impl Fn() -> F,
) -> Result<(), MailError>
where
    F: Future<Output = Result<(), MailError>>,
{
    let mut waits = waits.again.iter().skip(if has_proof { 1 } else { 3 });
    loop {
        let Err(error) = ask().await else {
            return Ok(());
        };
        let wait = waits.next();
        let wait = wait.filter(|_| error.class == ErrorClass::Unavailable);
        sleep(*wait.ok_or(error)?).await;
    }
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

#[cfg(test)]
mod tests {
    use emaigrator_core::ErrorCode;
    use futures_util::{future::ready, stream};

    use super::*;

    /// Ten deleted ones are no ten that fail, and one behind them still shows that the server is there.
    #[tokio::test]
    async fn a_deleted_message_is_no_outage() {
        for (good, is_found) in [("9", true), ("10", false)] {
            let ask = |(), id: String| {
                let class = ErrorClass::Gone;
                let code = ErrorCode::new("graph:404");
                let is_good = id == good;
                ready(is_good.then_some(()).ok_or(MailError { class, code }))
            };
            let others = stream::iter((0..20).map(|n| n.to_string()));
            let found = ask_others(others, &[()], None, ask).await.unwrap();
            assert_eq!(matches!(found, Others::Good(_)), is_found);
            assert!(!matches!(found, Others::Away));
        }
    }
}
