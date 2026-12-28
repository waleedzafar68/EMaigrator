//! The new mailbox at an IMAP server: its folders, the way in for a message, and what is there.
//!
//! Nothing here deletes, except the test of the connection, and that only the folder it has made.

use std::{
    collections::{HashMap, HashSet},
    num::NonZeroU32,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use async_trait::async_trait;
use emaigrator_core::{
    Attachments, Attempt, DestEntry, DestId, ErrorClass, Flags, Folder, FolderPath, FolderRole,
    IdentityKey, ListItem, ListQuery, MailDestination, MailError, MigrationKey, Part, SourceRef,
    WriteJournal, WriteRequest, Written, bracketed_message_id, lower, standard_folder,
};
use futures_core::stream::BoxStream;
use futures_util::stream;
use io_imap::types::{
    command::CommandBody,
    core::{AString, Literal},
    datetime::DateTime,
    extensions::{binary::LiteralOrLiteral8, namespace::Namespace},
    fetch::{MessageDataItemName, Section},
    flag::Flag,
    mailbox::Mailbox,
    response::{Code, Data},
    search::SearchKey,
    sequence::SequenceSet,
    status::{StatusDataItem, StatusDataItemName},
};
use time::OffsetDateTime;
use tokio::sync::{Mutex, MutexGuard};

use super::{
    client::{Session, Stage, error},
    parse::{encoded, folders, is_unreadable, path_of, role_of_the_name},
    source::{
        ImapSource, Slot, body, enter, examine, fetch, fetch_one, incomplete, is_passing, list,
        message, search,
    },
};
use crate::content_key::head;

/// The folder of the connection test. The texts of the errors name it.
const TEST_FOLDER: &str = "EMaigrator test";
/// Of a Message-ID, for the search. The answer is only a preselection.
const SEARCHED: usize = 200;
/// Messages per `FETCH`.
const SET: usize = 200;

pub struct ImapDestination {
    mailbox: Arc<ImapSource>,
    /// `None`: not read yet, or somebody changed the folders.
    names: Mutex<Option<Names>>,
    numbers: Mutex<Numbers>,
}

/// What we know of the numbers that the server gives to new messages. Never too high.
#[derive(Default)]
struct Numbers {
    /// By folder.
    next: HashMap<String, Next>,
    /// Before the first try of each message that is not there yet, as far as we know. After a lost
    /// answer all that came since is looked at. A search for the Message-ID is not enough: an index
    /// can lag behind, and Stalwart 1.3 never finds this header.
    tried: HashMap<MigrationKey, Next>,
}

/// The number of the next message in a folder.
#[derive(Clone, Copy)]
struct Next {
    uidvalidity: u32,
    uid: NonZeroU32,
}

/// The folders of the server, and how it writes their names. Nothing else knows the separator and
/// the prefix.
struct Names {
    folders: Vec<Folder>,
    /// In front of every folder except INBOX, as the server writes it.
    prefix: String,
    /// `None`: the server has no levels.
    separator: Option<char>,
    spaces: Spaces,
}

/// The prefixes that `NAMESPACE` tells, as they came. Empty when the server cannot tell.
#[derive(Default)]
struct Spaces {
    own: Vec<Vec<u8>>,
    of_others: Vec<Vec<u8>>,
}

impl Spaces {
    /// Where one prefix is below another one, the longer one counts. Cyrus gives the folders of all an
    /// empty one: then only what is below a prefix of ours is ours, unless the server tells none.
    fn is_of_others(&self, name: &[u8]) -> bool {
        let longest = |prefixes: &[Vec<u8>]| {
            let fitting = prefixes.iter().filter(|prefix| name.starts_with(prefix));
            fitting.map(Vec::len).max()
        };
        let ours = longest(&self.own).or(self.own.is_empty().then_some(0));
        longest(&self.of_others) > ours
    }
}

/// Where a path begins.
enum Start<'a> {
    There(Folder),
    /// A new folder below nothing.
    New(FolderRole, &'a str),
}

impl Names {
    /// The server's name of a folder. A sign of the name that is the separator would make two
    /// levels of it, so `_` takes its place. No name of ours holds a `/`: see the limits of IMAP.
    fn name(&self, parent: Option<&str>, segment: &str) -> String {
        let separator = self.separator.unwrap_or('/');
        let native = |segment: &str| match (parent, encoded(segment)) {
            (None, segment) => format!("{}{segment}", self.prefix),
            (Some(parent), segment) => format!("{parent}{separator}{segment}"),
        };
        let segment = segment.replace(separator, "_");
        let name = native(&segment);
        if self.find(&name).is_some() {
            return name;
        }
        // Many servers refuse a new folder with one of these.
        let is_odd = |c: char| c.is_control() || "*%".contains(c);
        native(&segment.replace(is_odd, "_"))
    }

    /// The folder that a standard name stands for, in whatever language, and the segments below.
    fn start<'a>(&self, path: &'a FolderPath) -> Option<(Start<'a>, &'a [String])> {
        let (role, length) = standard_folder(path);
        let (named, below) = path.segments().split_at_checked(length.max(1))?;
        let of_role = |folder: &&Folder| folder.role == role && folder.selectable;
        // Without a mark of the server two names can have one role. The choice must be the same in
        // each run, whatever the order of the list and whatever another program has added: so the
        // one with just this name goes first.
        let there = self.folders.iter().filter(of_role);
        let there = there.min_by_key(|folder| (folder.path.segments() != named, &folder.native));
        let start = match (role, there) {
            (FolderRole::None, _) | (_, None) => Start::New(role, named.last()?),
            (_, Some(there)) => Start::There(there.clone()),
        };
        Some((start, below))
    }

    fn find(&self, native: &str) -> Option<&Folder> {
        self.folders.iter().find(|folder| folder.native == native)
    }

    /// For a server that does not tell `Foo` from `foo`: it refuses the second one.
    fn find_alike(&self, native: &str) -> Option<&Folder> {
        let native = lower(native);
        let mut folders = self.folders.iter();
        folders.find(|folder| folder.selectable && lower(&folder.native) == native)
    }

    fn add(&mut self, native: String, role: FolderRole) -> Folder {
        self.folders.retain(|folder| folder.native != native);
        let folder = Folder {
            path: self.path(&native),
            native,
            role,
            selectable: true,
            hidden: false,
            count: None,
        };
        self.folders.push(folder.clone());
        folder
    }

    /// Without the prefix, so that a folder is found by the path that made it.
    fn path(&self, native: &str) -> FolderPath {
        let name = native.strip_prefix(self.prefix.as_str());
        let name = name.filter(|name| !name.is_empty()).unwrap_or(native);
        path_of(name.as_bytes(), self.separator)
    }
}

/// `mailbox`, for a command that names one.
fn mailbox(native: &str) -> Result<Mailbox<'static>, MailError> {
    Mailbox::try_from(native.to_owned()).map_err(|_| error(ErrorClass::Rejected, "imap:command-no"))
}

async fn read_names(session: &mut Session) -> Result<Names, MailError> {
    let (first, spaces) = namespace(session).await?;
    let mut out = list(session).await?;
    // Before the roles are given: else the mark of their folder hides the name of ours.
    out.data.retain(|data| match data {
        Data::List {
            mailbox: Mailbox::Other(name),
            ..
        } => !spaces.is_of_others(name.inner().as_ref()),
        _ => true,
    });
    let separators = out.data.iter().filter_map(|data| match data {
        Data::List { delimiter, .. } => Some(delimiter.map(|separator| separator.inner())),
        _ => None,
    });
    // Some servers give none for INBOX.
    let of_list = separators.max().flatten();
    let unreadable = || error(ErrorClass::Fatal, "imap:folder-list-unreadable");
    let folders = folders(out).ok_or_else(unreadable)?;
    let (prefix, separator) = first.unwrap_or_else(|| (guessed_prefix(&folders, of_list), of_list));
    let mut names = Names {
        folders: Vec::new(),
        prefix,
        separator,
        spaces,
    };
    // It is always there, also when the list leaves it out.
    if !folders
        .iter()
        .any(|folder| folder.role == FolderRole::Inbox)
    {
        names.add("INBOX".to_owned(), FolderRole::Inbox);
    }
    let given: HashSet<FolderRole> = folders.iter().map(|folder| folder.role).collect();
    for mut folder in folders {
        if folder.role != FolderRole::Inbox && !is_unreadable(&folder.native) {
            folder.path = names.path(&folder.native);
            // `folders` has read the name with the prefix.
            role_of_the_name(&mut folder, &given);
        }
        names.folders.push(folder);
    }
    Ok(names)
}

/// Prefix and separator of the first own namespace, `None` when the server cannot tell, and the
/// prefixes of all.
async fn namespace(
    session: &mut Session,
) -> Result<(Option<(String, Option<char>)>, Spaces), MailError> {
    let out = session
        .exchange(Stage::Other, CommandBody::Capability)
        .await?;
    let is_known = out.data.iter().any(|data| match data {
        // The library reads this word as one that it does not know.
        Data::Capability(words) => {
            let mut words = words.as_ref().iter().map(ToString::to_string);
            words.any(|word| word.eq_ignore_ascii_case("NAMESPACE"))
        }
        _ => false,
    });
    if !is_known {
        return Ok(Default::default());
    }
    let out = match session.exchange(Stage::Other, CommandBody::Namespace).await {
        Err(refused) if refused.class == ErrorClass::Rejected => return Ok(Default::default()),
        out => out?,
    };
    let told = out.data.iter().find_map(|data| match data {
        Data::Namespace {
            personal,
            other,
            shared,
        } => Some((personal, other, shared)),
        _ => None,
    });
    let Some((personal, other, shared)) = told else {
        return Ok(Default::default());
    };
    let first = personal.first().and_then(|own| {
        let prefix = String::from_utf8(own.prefix.as_ref().to_vec()).ok()?;
        Some((prefix, own.delimiter.map(|separator| separator.inner())))
    });
    let prefix = |space: &Namespace<'_>| space.prefix.as_ref().to_vec();
    let spaces = Spaces {
        own: personal.iter().map(prefix).collect(),
        of_others: other.iter().chain(shared).map(prefix).collect(),
    };
    Ok((first, spaces))
}

/// `INBOX.` when every other folder is below INBOX.
fn guessed_prefix(folders: &[Folder], separator: Option<char>) -> String {
    let Some(separator) = separator else {
        return String::new();
    };
    let prefix = format!("INBOX{separator}");
    let mut others = folders
        .iter()
        .filter(|folder| folder.role != FolderRole::Inbox)
        .peekable();
    let is_below = |folder: &Folder| {
        let start = folder.native.get(..prefix.len());
        start.is_some_and(|start| start.eq_ignore_ascii_case(&prefix))
    };
    let first = others
        .peek()
        .and_then(|first| first.native.get(..prefix.len()));
    let first = first.map(str::to_owned);
    first.filter(|_| others.all(is_below)).unwrap_or_default()
}

/// `7:101:INBOX`: UIDVALIDITY, UID and the server's name of the folder, because two folders can have
/// the same two numbers. UID 0: the message is there, but the server did not tell its number.
fn dest_id(uidvalidity: u32, uid: u32, native: &str) -> DestId {
    DestId(format!("{uidvalidity}:{uid}:{native}"))
}

fn parts_of(id: &DestId) -> Option<(u32, u32, &str)> {
    let mut parts = id.0.splitn(3, ':');
    let numbers = (parts.next()?.parse().ok()?, parts.next()?.parse().ok()?);
    Some((numbers.0, numbers.1, parts.next()?))
}

/// The id tells no message of this folder any more, though its message can be there: the server has given
/// the folder a new UIDVALIDITY, or it never told the number.
fn is_old(id: &DestId, uidvalidity: u32, native: &str) -> bool {
    parts_of(id).is_some_and(|(validity, uid, name)| {
        name == native && (validity != uidvalidity || uid == 0)
    })
}

fn has_no_number(id: &DestId) -> bool {
    parts_of(id).is_some_and(|(_, uid, _)| uid == 0)
}

/// A message in the open folder.
struct Hit {
    uid: NonZeroU32,
    received_at: Option<OffsetDateTime>,
}

impl Hit {
    /// Other mail with the same Message-ID has another second: that of the person, or of another
    /// program. `sent`: the date that we gave to ours.
    fn has_date(&self, sent: Option<OffsetDateTime>) -> bool {
        let dates = self.received_at.zip(sent);
        dates.is_none_or(|(there, sent)| there.unix_timestamp() == sent.unix_timestamp())
    }
}

/// The messages of the open folder with this Message-ID, by number. For a message without one: those
/// that have none either. `from`: only from this number on, and no index has to know them.
async fn alike(
    session: &mut Session,
    id: Option<&str>,
    from: Option<NonZeroU32>,
) -> Result<Vec<Hit>, MailError> {
    use MessageDataItemName::{Envelope, InternalDate, Uid};

    let wanted = id.and_then(IdentityKey::from_message_id);
    let key = match (id.and_then(bracketed_message_id), from) {
        (_, Some(from)) => SearchKey::Uid(SequenceSet::from(from..)),
        (Some(id), None) => {
            // A server finds a part of a value too, and the brackets can be missing there. So the
            // longest part is asked for that every server can read.
            let plain = id
                .trim_matches(['<', '>'])
                .split(|c: char| !c.is_ascii_graphic());
            let part = plain.max_by_key(|part| part.len()).unwrap_or_default();
            let part = part.get(..SEARCHED).unwrap_or(part);
            let words = (
                AString::try_from("Message-ID"),
                AString::try_from(part.to_owned()),
            );
            let (Ok(name), Ok(part)) = words else {
                return Err(session.nonsense());
            };
            SearchKey::Header(name, part)
        }
        (None, None) => return Ok(Vec::new()),
    };
    // `5:*` also means the last message when it has a smaller number.
    let least = from.map_or(1, NonZeroU32::get);
    let mut hits = search(session, vec![key]).await?.uids;
    hits.retain(|uid| uid.get() >= least);
    let mut same = Vec::new();
    for hits in hits.chunks(SET) {
        let items = vec![Uid, InternalDate, Envelope];
        let mut found = fetch(session, Stage::Fetch, hits, items).await?.found;
        for &uid in hits {
            let mut record = found.remove(&uid).unwrap_or_default();
            if record.header.is_none() {
                // Its `ENVELOPE` could not be read. Taken for another message, ours would be written again.
                let items = vec![Uid, InternalDate, body(Some(Section::Header(None)))];
                record = match fetch_one(session, Stage::Fetch, uid, items).await {
                    Err(error) if error.class == ErrorClass::Gone => continue,
                    whole => whole?,
                };
            }
            let id = record.header.and_then(|header| head(&header).message_id);
            if id.as_deref().and_then(IdentityKey::from_message_id) == wanted {
                let received_at = record.received_at;
                same.push(Hit { uid, received_at });
            }
        }
    }
    Ok(same)
}

/// `None`: the server does not tell it.
async fn next_uid(session: &mut Session, native: &str) -> Result<Option<Next>, MailError> {
    let command = CommandBody::Status {
        mailbox: mailbox(native)?,
        item_names: vec![StatusDataItemName::UidNext, StatusDataItemName::UidValidity].into(),
    };
    let out = match session.exchange(Stage::Count, command).await {
        // The write says what is wrong with the folder.
        Err(error) if matches!(error.class, ErrorClass::Rejected | ErrorClass::Gone) => {
            return Ok(None);
        }
        out => out?,
    };
    let items = out.data.iter().find_map(|data| match data {
        Data::Status { items, .. } => Some(items.as_ref()),
        _ => None,
    });
    let (mut next, mut validity) = (None, None);
    for item in items.unwrap_or_default() {
        match item {
            StatusDataItem::UidNext(uid) => next = Some(*uid),
            StatusDataItem::UidValidity(value) => validity = Some(value.get()),
            _ => {}
        }
    }
    let next = next.zip(validity);
    Ok(next.map(|(uid, uidvalidity)| Next { uidvalidity, uid }))
}

impl ImapDestination {
    pub fn new(mailbox: Arc<ImapSource>) -> Self {
        Self {
            mailbox,
            names: Mutex::default(),
            numbers: Mutex::default(),
        }
    }

    /// Where the next message of this folder goes, or a number before that.
    async fn next(&self, session: &mut Session, native: &str) -> Result<Option<Next>, MailError> {
        let mut numbers = self.numbers.lock().await;
        if let Some(next) = numbers.next.get(native) {
            return Ok(Some(*next));
        }
        let next = next_uid(session, native).await?;
        numbers
            .next
            .extend(next.map(|next| (native.to_owned(), next)));
        Ok(next)
    }

    /// The message of this key is there, and `uid` is its number.
    async fn arrived(
        &self,
        key: Option<MigrationKey>,
        native: &str,
        uidvalidity: u32,
        uid: Option<NonZeroU32>,
    ) -> DestId {
        let mut numbers = self.numbers.lock().await;
        if let Some(key) = key {
            numbers.tried.remove(&key);
        }
        if let Some(uid) = uid.and_then(|uid| uid.checked_add(1)) {
            let next = Next { uidvalidity, uid };
            numbers.next.insert(native.to_owned(), next);
        }
        dest_id(uidvalidity, uid.map_or(0, NonZeroU32::get), native)
    }

    /// Locked until the end, so that two calls never make one folder twice.
    async fn names(&self) -> (MutexGuard<'_, Option<Names>>, Slot<'_>) {
        let names = self.names.lock().await;
        (names, self.mailbox.slot().await)
    }

    async fn loaded<'a>(
        kept: &'a mut Option<Names>,
        session: &mut Session,
    ) -> Result<&'a mut Names, MailError> {
        let names = match kept.take() {
            Some(names) => names,
            None => read_names(session).await?,
        };
        Ok(kept.insert(names))
    }

    /// The folder, and whether this call has made it.
    async fn ensure(&self, path: &FolderPath) -> Result<(Folder, bool), MailError> {
        let (mut kept, mut slot) = self.names().await;
        let session = slot.session().await?;
        let names = Self::loaded(&mut kept, session).await?;
        let refused = || error(ErrorClass::Rejected, "imap:folder-not-created");
        let (start, below) = names.start(path).ok_or_else(refused)?;
        let (mut at, mut made) = match start {
            Start::There(folder) => (folder, false),
            Start::New(role, segment) => {
                let name = names.name(None, segment);
                Self::make(names, session, name, role, below.is_empty()).await?
            }
        };
        for (depth, segment) in below.iter().enumerate() {
            let name = names.name(Some(&at.native), segment);
            let is_last = depth + 1 == below.len();
            (at, made) = Self::make(names, session, name, FolderRole::None, is_last).await?;
        }
        Ok((at, made))
    }

    /// One folder, unless it is there. A parent that the server refuses is no error yet: it may be
    /// only a name, or not needed.
    async fn make(
        names: &mut Names,
        session: &mut Session,
        native: String,
        role: FolderRole,
        is_last: bool,
    ) -> Result<(Folder, bool), MailError> {
        let there = names.find(&native);
        if let Some(there) = there.filter(|there| there.selectable || !is_last) {
            return Ok((there.clone(), false));
        }
        if names.spaces.is_of_others(native.as_bytes()) {
            tracing::warn!("a folder would be one of somebody else");
            return Err(error(ErrorClass::Rejected, "imap:folder-not-created"));
        }
        let command = CommandBody::Create {
            mailbox: mailbox(&native)?,
        };
        let refused = match session.exchange(Stage::Create, command).await {
            Ok(_) => {
                // Empty, so nobody has to list it. Asked again, the answer is another one.
                let count = Some(0);
                let made = names.add(native, role);
                if made.path.segments() != [TEST_FOLDER] {
                    let command = CommandBody::Subscribe {
                        mailbox: mailbox(&made.native)?,
                    };
                    // Many mail programs hide a folder without it. The mail is there all the same.
                    if let Err(refused) = session.exchange(Stage::Other, command).await {
                        tracing::warn!(code = %refused.code, "a new folder is not subscribed");
                        if session.broken {
                            return Err(refused);
                        }
                    }
                }
                return Ok((Folder { count, ..made }, true));
            }
            Err(refused) if refused.class == ErrorClass::Rejected => refused,
            Err(failed) => return Err(failed),
        };
        // Somebody else has made it, or the server does not tell small letters from capitals.
        *names = read_names(session).await?;
        if let Some(there) = names.find_alike(&native) {
            return Ok((there.clone(), false));
        }
        if is_last {
            tracing::warn!(code = %refused.code, "the server refuses to make a folder");
            return Err(error(ErrorClass::Rejected, "imap:folder-not-created"));
        }
        let path = names.path(&native);
        let parent = Folder {
            path,
            native,
            role,
            selectable: false,
            hidden: false,
            count: None,
        };
        Ok((parent, false))
    }

    /// Adds the message and gives its id.
    async fn append(
        &self,
        key: Option<MigrationKey>,
        native: &str,
        message: &[u8],
        message_id: Option<&str>,
        flags: Flags,
        received_at: Option<OffsetDateTime>,
    ) -> Result<DestId, MailError> {
        let mut slot = self.mailbox.slot().await;
        let session = slot.session().await?;
        let next = self.next(session, native).await?;
        if let Some((key, next)) = key.zip(next) {
            self.numbers.lock().await.tried.entry(key).or_insert(next);
        }
        let set = [
            (flags.seen, Flag::Seen),
            (flags.flagged, Flag::Flagged),
            (flags.answered, Flag::Answered),
            (flags.draft, Flag::Draft),
        ];
        let date = received_at.and_then(|date| {
            let date = chrono::DateTime::from_timestamp(date.unix_timestamp(), 0)?;
            DateTime::try_from(date.fixed_offset()).ok()
        });
        let nothing = Literal::try_from(Vec::new()).map_err(|_| session.nonsense())?;
        let command = CommandBody::Append {
            mailbox: mailbox(native)?,
            flags: set
                .into_iter()
                .filter_map(|(is, flag)| is.then_some(flag))
                .collect(),
            date,
            message: LiteralOrLiteral8::Literal(nothing),
        };
        let out = match session.append(command, message).await {
            Err(error) if is_passing(&error) => {
                // It can be there all the same. A twin that is written next must look only at what comes after it.
                self.numbers.lock().await.next.remove(native);
                return Err(error);
            }
            out => out?,
        };
        if let Some(Code::AppendUid { uid_validity, uid }) = out.tagged.and_then(|t| t.body.code) {
            return Ok(self
                .arrived(key, native, uid_validity.get(), Some(uid))
                .await);
        }
        // The message is there. No error from here on may let the runner write it again.
        let found = async {
            let uidvalidity = examine(session, native).await?.uidvalidity;
            let next = next.filter(|next| next.uidvalidity == uidvalidity);
            let same = alike(session, message_id, next.map(|next| next.uid)).await;
            let mut same = same.unwrap_or_default().into_iter().rev();
            let ours = same.find(|hit| hit.has_date(received_at));
            Ok::<_, MailError>((uidvalidity, ours.map(|hit| hit.uid)))
        };
        let (uidvalidity, uid) = found.await.unwrap_or_default();
        Ok(self.arrived(key, native, uidvalidity, uid).await)
    }

    /// The copy that an earlier try has left, when its answer was lost.
    ///
    /// Known limit: where the place of the first try says nothing, because the server does not tell it
    /// or has numbered the folder anew since we last wrote into it, only the search is left. When that
    /// does not find this header either, the message is written again and is there twice.
    async fn look_first(
        &self,
        native: &str,
        request: &WriteRequest<'_>,
    ) -> Result<Option<DestId>, MailError> {
        let id = request.meta.message_id.as_deref();
        if id.and_then(IdentityKey::from_message_id).is_none() {
            return Ok(None);
        }
        let mut slot = self.mailbox.slot().await;
        let session = slot.session().await?;
        // Opened anew: a folder that is open may not show yet what another session has written.
        let uidvalidity = match examine(session, native).await {
            Ok(folder) => folder.uidvalidity,
            Err(error) if error.class == ErrorClass::Gone => return Ok(None),
            Err(error) => return Err(error),
        };
        let since = {
            let mut numbers = self.numbers.lock().await;
            // A place in the old numbers says nothing any more. The next try asks for a new one.
            let is_past = |next: &Next| next.uidvalidity != uidvalidity;
            if numbers.next.get(native).is_some_and(is_past) {
                numbers.next.remove(native);
            }
            if numbers.tried.get(&request.key).is_some_and(is_past) {
                numbers.tried.remove(&request.key);
            }
            numbers.tried.get(&request.key).copied()
        };
        let hits = alike(session, id, since.map(|next| next.uid)).await?;
        let is_free = |hit: &Hit| {
            let id = dest_id(uidvalidity, hit.uid.get(), native);
            !request.taken.contains(&id)
        };
        // The copy of an old id has another number now, and it is older than ours. Of those that came
        // since our first try only a copy can be one whose number the server never told.
        let old = |id: &&DestId| match since {
            Some(_) => is_old(id, uidvalidity, native) && has_no_number(id),
            None => is_old(id, uidvalidity, native),
        };
        let old = request.taken.iter().filter(old).count();
        let mut free = hits.into_iter().filter(is_free).skip(old);
        let Some(ours) = free.find(|hit| hit.has_date(request.meta.received_at)) else {
            return Ok(None);
        };
        let key = Some(request.key);
        let there = self.arrived(key, native, uidvalidity, Some(ours.uid)).await;
        Ok(Some(there))
    }

    /// Makes a folder, puts a message into it and takes the folder away again. Never looks into or
    /// writes to a folder of the user. `left`: it would leave its folder if it ended now.
    pub async fn may_write(&self, left: &AtomicBool) -> Result<(), MailError> {
        let is_left = || error(ErrorClass::Fatal, "imap:test-folder-left");
        let path = FolderPath(vec![TEST_FOLDER.to_owned()]);
        let (folder, made) = match self.ensure(&path).await {
            // Was only the answer to `CREATE` lost? Then nobody can say who has made the folder.
            Err(error) if is_passing(&error) => {
                *self.names.lock().await = None;
                let folders = self.list_folders().await.unwrap_or_default();
                let is_there = folders.iter().any(|folder| folder.path == path);
                return Err(if is_there { is_left() } else { error });
            }
            folder => folder?,
        };
        left.store(made, Ordering::Relaxed);
        // Nobody shall count it as new mail.
        let flags = Flags {
            seen: true,
            ..Flags::default()
        };
        let message = format!(
            "From: EMaigrator <emaigrator@localhost>\r\nSubject: {TEST_FOLDER}\r\n\r\n\
             A test of the connection. You can delete this message and its folder.\r\n"
        );
        let written = self
            .append(None, &folder.native, message.as_bytes(), None, flags, None)
            .await;
        if made {
            let mut slot = self.mailbox.slot().await;
            let command = CommandBody::Delete {
                mailbox: mailbox(&folder.native)?,
            };
            let deleted = slot.session().await?.exchange(Stage::Other, command).await;
            if let Err(refused) = deleted {
                tracing::warn!(code = %refused.code, "the folder of the connection test is left");
                written?;
                return Err(is_left());
            }
        }
        written.map(drop)
    }
}

#[async_trait]
impl MailDestination for ImapDestination {
    fn stores_key(&self) -> bool {
        false
    }

    fn is_renumbered(&self, id: &DestId, now: Option<&DestId>) -> bool {
        let is_old = |(uidvalidity, _, native): (_, _, &str)| is_old(id, uidvalidity, native);
        now.is_none_or(|now| parts_of(now).is_some_and(is_old))
    }

    async fn list_folders(&self) -> Result<Vec<Folder>, MailError> {
        let (mut kept, mut slot) = self.names().await;
        let names = Self::loaded(&mut kept, slot.session().await?).await?;
        Ok(names.folders.clone())
    }

    async fn ensure_folder(&self, path: &FolderPath) -> Result<Folder, MailError> {
        self.ensure(path).await.map(|(folder, _)| folder)
    }

    async fn write(
        &self,
        to: &Folder,
        request: WriteRequest<'_>,
        _journal: &dyn WriteJournal,
    ) -> Result<Written, MailError> {
        if let Attempt::Repeat { .. } = request.attempt {
            let found = self.look_first(&to.native, &request).await;
            let found = found.map_err(|error| {
                if error.class != ErrorClass::Rejected {
                    return error;
                }
                // It says nothing about the message, whose copy may be there.
                tracing::warn!(code = %error.code, "the server refuses the look for a copy");
                incomplete()
            });
            if let Some(there) = found? {
                return Ok(Written::AlreadyThere(there));
            }
        }
        let meta = request.meta;
        let id = meta.message_id.as_deref();
        let done = self
            .append(
                Some(request.key),
                &to.native,
                &request.raw.0,
                id,
                meta.flags,
                meta.received_at,
            )
            .await;
        done.map(Written::Created).map_err(|error| {
            if error.class != ErrorClass::Gone {
                return error;
            }
            // Somebody deleted the folder. The next claim makes it again.
            super::client::error(ErrorClass::Unavailable, "imap:folder-not-found")
        })
    }

    fn list_entries<'a>(
        &'a self,
        folder: &'a Folder,
    ) -> BoxStream<'a, Result<DestEntry, MailError>> {
        let listing = self.mailbox.listing(folder, ListQuery::default(), false);
        Box::pin(stream::unfold(listing, move |mut listing| async move {
            let entry = listing.next().await?.map(|item| {
                // One that cannot be read is there all the same.
                let (at, message_id, received_at) = match item {
                    ListItem::Message(meta) => (meta.at, meta.message_id, meta.received_at),
                    ListItem::Unreadable { at, .. } => (at, None, None),
                };
                DestEntry {
                    id: DestId(format!("{}:{}", at.0, folder.native)),
                    message_id,
                    key: None,
                    received_at,
                    attachments: Attachments::Unknown,
                }
            });
            Some((entry, listing))
        }))
    }

    async fn add_attachments(
        &self,
        _folder: &Folder,
        _at: &DestId,
        _parts: Vec<Part>,
    ) -> Result<(), MailError> {
        // No message at an IMAP server can be changed.
        Err(error(ErrorClass::Rejected, "imap:cannot-add-attachment"))
    }

    async fn attachments_of(
        &self,
        _folder: &Folder,
        at: &DestId,
    ) -> Result<Attachments, MailError> {
        let gone = || error(ErrorClass::Gone, "imap:message-gone");
        let (uidvalidity, uid, native) = parts_of(at).ok_or_else(gone)?;
        let uid = NonZeroU32::new(uid).ok_or_else(gone)?;
        let mut slot = self.mailbox.slot().await;
        let session = slot.session().await?;
        enter(session, native, uidvalidity).await?;
        let items = {
            use MessageDataItemName::{BodyStructure, Envelope, Uid};
            vec![Uid, Envelope, BodyStructure]
        };
        let record = fetch_one(session, Stage::Fetch, uid, items).await?;
        let query = ListQuery {
            attachments: true,
            ..ListQuery::default()
        };
        let at = SourceRef(at.0.clone());
        let found = message(session, uid, record, (query, false), at).await?;
        Ok(found.map_or(Attachments::Unknown, |meta| meta.attachments))
    }
}
