#![allow(clippy::unwrap_used)]
//! A destination that outlives the process that writes to it: a table in schema `outside` of the test
//! database. It does what CONTRACTS section 6 asks of a destination.

use std::{ops::RangeInclusive, time::Duration};

use async_trait::async_trait;
use emaigrator_connectors::{ConnectorFactory, Endpoint};
use emaigrator_core::{
    Attachments, Attempt, DestEntry, DestId, Flags, Folder, FolderPath, FolderRole, IdentityKey,
    ItemKind, ListItem, ListQuery, MailDestination, MailError, MailSource, MessageMeta,
    MigrationKey, Opened, Part, Probe, RawMessage, Side, SourceCaps, SourceRef, WriteJournal,
    WriteRequest, Written,
};
use emaigrator_testkit::message;
use futures_util::{
    StreamExt,
    stream::{self, BoxStream},
};
use sqlx::PgPool;
use tokio::time::sleep;
use uuid::Uuid;

/// Both ends of every mailbox. The source is made by a fixed rule and is the same for each address.
///
/// Stop points, in the order of a run: `source`, `list:<folder>`, `open:<n>`, `entry:<n>` (before the
/// first request for message n), `drafted:<n>` (the draft exists), `noted:<n>` (the ledger has its id),
/// `filed:<n>` (complete and in its folder), `check:<folder>` (listed again after the copy).
#[derive(Clone)]
pub struct Durable {
    /// Never the pool of the `Store`.
    pub pool: PgPool,
    /// Stored with each message that this process writes.
    pub writer: String,
    /// The process prints `at <point>` here and goes no further before `go`.
    pub stop_at: Option<String>,
    /// What each message takes: one quarter before the draft, one before the ledger has its id, one before
    /// it is filed, and one before the engine knows that.
    pub delay: Duration,
    /// Ignores `Attempt::Repeat` and lists nothing.
    pub blind: bool,
    /// 20: 12 in folder 1 and 8 in folder 2. Any other number: all in folder 1. The first two of a
    /// folder share one Message-ID.
    pub messages: usize,
}

/// `folder` null: a draft.
pub async fn create(pool: &PgPool) {
    let table = "create schema outside;
        create table outside.mail
            (id text primary key, mailbox text, folder text, key text, writer text)";
    sqlx::raw_sql(table).execute(pool).await.unwrap();
}

/// Whoever waits at its stop point goes on.
pub async fn go(pool: &PgPool) {
    let go = sqlx::query("create table outside.go ()").execute(pool);
    go.await.unwrap();
}

/// (filed, distinct pairs of mailbox and migration key, drafts)
pub async fn totals(pool: &PgPool) -> (i64, i64, i64) {
    let totals = "select count(*) filter (where folder is not null),
                         count(distinct (mailbox, key)) filter (where folder is not null),
                         count(*) filter (where folder is null)
                  from outside.mail";
    sqlx::query_as(totals).fetch_one(pool).await.unwrap()
}

struct Mailbox {
    ends: Durable,
    address: String,
}

impl Durable {
    pub async fn stop(&self, point: &str) {
        if self.stop_at.as_deref() == Some(point) {
            println!("at {point}");
            let go = "select to_regclass('outside.go') is not null";
            while !sqlx::query_scalar::<_, bool>(go)
                .fetch_one(&self.pool)
                .await
                .unwrap()
            {
                sleep(Duration::from_millis(10)).await;
            }
        }
    }

    fn mailbox(&self, at: &Endpoint) -> Mailbox {
        Mailbox {
            ends: self.clone(),
            address: at.mailbox.as_str().to_owned(),
        }
    }

    fn numbers(&self, folder: &str) -> RangeInclusive<usize> {
        match (self.messages, folder) {
            (20, "1") => 1..=12,
            (20, _) => 13..=20,
            (all, _) => 1..=all,
        }
    }
}

fn folder(name: &str, count: i64) -> Folder {
    Folder {
        path: FolderPath(vec![name.to_owned()]),
        native: name.to_owned(),
        role: FolderRole::None,
        selectable: true,
        hidden: false,
        count: Some(count.unsigned_abs()),
    }
}

#[async_trait]
impl ConnectorFactory for Durable {
    async fn source(&self, at: &Endpoint) -> Result<Box<dyn MailSource>, MailError> {
        self.stop("source").await;
        Ok(Box::new(self.mailbox(at)))
    }

    async fn destination(&self, at: &Endpoint) -> Result<Box<dyn MailDestination>, MailError> {
        Ok(Box::new(self.mailbox(at)))
    }

    async fn probe(&self, _: Side, _: &Endpoint) -> Result<Probe, MailError> {
        unimplemented!("nobody tests a connection here")
    }
}

#[async_trait]
impl MailSource for Mailbox {
    fn caps(&self) -> SourceCaps {
        SourceCaps {
            flags: false,
            received_date: false,
            date_filter: false,
            counts: false,
            attachments: false,
            cheap_listing: true,
            ids_survive_moves: false,
        }
    }

    async fn list_folders(&self) -> Result<Vec<Folder>, MailError> {
        let names: &[&str] = if self.ends.messages == 20 {
            &["1", "2"]
        } else {
            &["1"]
        };
        let count = |name| self.ends.numbers(name).count().try_into().unwrap();
        Ok(names
            .iter()
            .map(|&name| folder(name, count(name)))
            .collect())
    }

    fn list_messages<'a>(
        &'a self,
        folder: &'a Folder,
        _: ListQuery,
    ) -> BoxStream<'a, Result<ListItem, MailError>> {
        let listed = async move {
            let step = "select case when bool_and(enumerated_run = 1) then 'check' else 'list' end
                        from mailboxes";
            let step = sqlx::query_scalar::<_, String>(step).fetch_one(&self.ends.pool);
            let step = step.await.unwrap();
            self.ends.stop(&format!("{step}:{}", folder.native)).await;
            let numbers = self.ends.numbers(&folder.native);
            let twin = *numbers.start() + 1;
            stream::iter(numbers).map(move |n| {
                let id = format!("m{}@example.com", if n == twin { n - 1 } else { n });
                Ok(ListItem::Message(Box::new(MessageMeta {
                    at: SourceRef(n.to_string()),
                    identity: IdentityKey::from_message_id(&id).unwrap(),
                    message_id: Some(id),
                    received_at: None,
                    subject: None,
                    flags: Flags::default(),
                    labels: vec![],
                    size: Some(1000),
                    attachments: Attachments::Unknown,
                    kind: ItemKind::Mail,
                })))
            })
        };
        stream::once(listed).flatten().boxed()
    }

    async fn open(&self, _: &Folder, at: &SourceRef) -> Result<Opened, MailError> {
        self.ends.stop(&format!("open:{}", at.0)).await;
        Ok(Opened {
            raw: RawMessage(message(None, "subject", "body", &[]).into()),
            flags: Flags::default(),
            labels: vec![],
        })
    }
}

#[async_trait]
impl MailDestination for Mailbox {
    async fn list_folders(&self) -> Result<Vec<Folder>, MailError> {
        let folders = "select folder, count(*) from outside.mail
                       where mailbox = $1 and folder is not null group by folder";
        let folders: Vec<(String, i64)> = sqlx::query_as(folders)
            .bind(&self.address)
            .fetch_all(&self.ends.pool)
            .await
            .unwrap();
        let folders = folders.iter().map(|(name, count)| folder(name, *count));
        Ok(folders.collect())
    }

    async fn ensure_folder(&self, path: &FolderPath) -> Result<Folder, MailError> {
        let count = "select count(*) from outside.mail where mailbox = $1 and folder = $2";
        let count = sqlx::query_scalar(count)
            .bind(&self.address)
            .bind(path.name())
            .fetch_one(&self.ends.pool);
        Ok(folder(path.name(), count.await.unwrap()))
    }

    async fn write(
        &self,
        to: &Folder,
        request: WriteRequest<'_>,
        journal: &dyn WriteJournal,
    ) -> Result<Written, MailError> {
        let (ends, n) = (&self.ends, &request.meta.at.0);
        let key = request.key.to_hex();
        ends.stop(&format!("entry:{n}")).await;
        sleep(ends.delay / 4).await;
        if let Attempt::Repeat { draft } = &request.attempt
            && !ends.blind
        {
            let there = "select id from outside.mail
                         where mailbox = $1 and folder = $2 and key = $3";
            let there: Option<String> = sqlx::query_scalar(there)
                .bind(&self.address)
                .bind(&to.native)
                .bind(&key)
                .fetch_optional(&ends.pool)
                .await
                .unwrap();
            if let Some(id) = there {
                return Ok(Written::AlreadyThere(DestId(id)));
            }
            if let Some(DestId(draft)) = draft {
                let half = "delete from outside.mail
                            where id = $1 and mailbox = $2 and folder is null";
                let half = sqlx::query(half).bind(draft).bind(&self.address);
                half.execute(&ends.pool).await.unwrap();
            }
        }

        let id = DestId(Uuid::now_v7().to_string());
        let draft = "insert into outside.mail (id, mailbox, writer) values ($1, $2, $3)";
        let draft = sqlx::query(draft)
            .bind(&id.0)
            .bind(&self.address)
            .bind(&ends.writer);
        draft.execute(&ends.pool).await.unwrap();
        ends.stop(&format!("drafted:{n}")).await;
        sleep(ends.delay / 4).await;
        journal.draft_created(&id).await?;
        ends.stop(&format!("noted:{n}")).await;
        sleep(ends.delay / 4).await;
        let file = "update outside.mail set folder = $2, key = $3 where id = $1";
        let file = sqlx::query(file).bind(&id.0).bind(&to.native).bind(&key);
        let filed = file.execute(&ends.pool).await.unwrap().rows_affected();
        assert_eq!(
            filed, 1,
            "somebody deleted the draft of a write in progress"
        );
        ends.stop(&format!("filed:{n}")).await;
        sleep(ends.delay / 4).await;
        Ok(Written::Created(id))
    }

    fn list_entries<'a>(
        &'a self,
        folder: &'a Folder,
        _: bool,
    ) -> BoxStream<'a, Result<DestEntry, MailError>> {
        let entries = "select id, decode(key, 'hex') from outside.mail
                       where mailbox = $1 and folder = $2 and not $3";
        sqlx::query_as(entries)
            .bind(&self.address)
            .bind(&folder.native)
            .bind(self.ends.blind)
            .fetch(&self.ends.pool)
            .map(|entry| {
                let (id, key): (String, Vec<u8>) = entry.unwrap();
                Ok(DestEntry {
                    id: DestId(id),
                    message_id: None,
                    received_at: None,
                    key: Some(MigrationKey(key.try_into().unwrap())),
                    attachments: Attachments::Unknown,
                })
            })
            .boxed()
    }

    async fn add_attachments(&self, _: &Folder, _: &DestId, _: Vec<Part>) -> Result<(), MailError> {
        unimplemented!("no reconcile here")
    }
}
