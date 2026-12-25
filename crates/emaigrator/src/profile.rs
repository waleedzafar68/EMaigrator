//! The profile of one migration, a JSON file. No error repeats a value of it, except
//! the name of an unknown provider: a secret may stand in the wrong place.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    io::ErrorKind,
    path::Path,
};

use emaigrator_connectors::{ConnectionSpec, providers};
use emaigrator_core::{Account, AuthMethod, FolderPath, ProviderId, Side};
use emaigrator_engine::{Pair, Scope};
use serde::{
    Deserialize, Deserializer,
    de::{DeserializeOwned, MapAccess, Visitor},
};
use serde_json::{Map, Value};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use crate::cli::Failure;

const SECRET_WORDS: [&str; 6] = ["password", "secret", "token", "apikey", "key", "credential"];

/// One side, checked. Without its secret.
#[derive(Clone, Debug)]
pub struct Connection {
    pub side: Side,
    pub auth: AuthMethod,
    pub spec: ConnectionSpec,
    pub account: Account,
}

/// The file, read but not checked: `connect test` needs only one side of it.
#[derive(Debug)]
pub struct Profile(Map<String, Value>);

#[derive(Deserialize)]
#[serde(expecting = "an object")]
struct RawConnection {
    provider: String,
    auth: String,
    #[serde(default)]
    settings: BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(expecting = "an object")]
struct RawScope {
    #[serde(default)]
    isbatch: bool,
    #[serde(default)]
    pairs: Vec<RawPair>,
    includefolders: Option<Value>,
    excludefolders: Option<Value>,
    since: Option<String>,
    before: Option<String>,
}

#[derive(Deserialize)]
#[serde(expecting = "an object")]
struct RawPair {
    sourcemailbox: String,
    destmailbox: String,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawPath {
    List(Vec<String>),
    Text(String),
}

impl Profile {
    pub fn read(file: Option<&Path>) -> Result<Self, Failure> {
        let file =
            file.ok_or_else(|| Failure::config("No --profile specified. Pass --profile <path>."))?;
        let shown = full(file);
        let text = std::fs::read_to_string(file).map_err(|error| {
            Failure::config(match error.kind() {
                ErrorKind::NotFound => format!("Profile file not found: {shown}"),
                _ => format!("Profile file cannot be read: {shown}: {error}"),
            })
        })?;
        Self::parse(&text)
    }

    pub fn parse(text: &str) -> Result<Self, Failure> {
        // These errors name a place in the file and quote nothing of it.
        let value = serde_json::from_str(text).map_err(|error| invalid(&error.to_string()))?;
        let top = match lowered(value, false)? {
            Value::Object(top) => top,
            Value::Null => return Err(Failure::config("Profile file deserialized to null.")),
            _ => return Err(invalid("expected an object")),
        };
        // A misspelled `excludeFolders` would copy mail that the user left out. The connectors check `settings`.
        let object = |name| top.get(name).and_then(Value::as_object);
        let scope = object("scope");
        // `tenantId` is of the .NET version and means nothing here.
        let all = ["from", "to", "scope", "storesubjects", "tenantid"];
        only_known("", Some(&top), &all)?;
        for side in ["from", "to"] {
            only_known(side, object(side), &["provider", "auth", "settings"])?;
        }
        let filters = ["includefolders", "excludefolders", "since", "before"];
        only_known(
            "scope",
            scope,
            &[&filters[..], &["isbatch", "pairs"]].concat(),
        )?;
        let pairs = scope
            .and_then(|scope| scope.get("pairs"))
            .and_then(Value::as_array);
        for pair in pairs.into_iter().flatten() {
            only_known(
                "scope.pairs",
                pair.as_object(),
                &["sourcemailbox", "destmailbox"],
            )?;
        }
        for side in ["from", "to"] {
            let settings = top.get(side).and_then(|side| side.get("settings"));
            for key in settings
                .and_then(Value::as_object)
                .into_iter()
                .flat_map(Map::keys)
            {
                let lower = key.to_lowercase();
                if SECRET_WORDS.iter().any(|word| lower.contains(word)) {
                    return Err(Failure::config(format!(
                        "Profile setting '{key}' looks like a secret. Secrets must NOT be stored in the profile file. \
                         Pass them via an environment variable (EMAIGRATOR_SECRET_FROM / _TO) or the secure interactive \
                         prompt instead."
                    )));
                }
            }
        }
        Ok(Self(top))
    }

    pub fn connection(&self, side: Side) -> Result<Connection, Failure> {
        let name = match side {
            Side::From => "from",
            Side::To => "to",
        };
        let raw: RawConnection = self.part(name)?;
        let id = &raw.provider;
        let known = ProviderId::deserialize(Value::from(id.to_lowercase())).ok();
        let info = known.and_then(|id| providers().iter().find(|info| info.id == id));
        let Some(info) = info else {
            return Err(Failure::config(format!(
                "No connector plugin registered for provider '{id}'."
            )));
        };
        let fits = match side {
            Side::From => info.can_be_source,
            Side::To => info.can_be_destination,
        };
        if !fits {
            return Err(wrong(
                name,
                &format!("provider: {id} does not work on this side yet"),
            ));
        }
        let methods = info.supported_auth.iter().copied();
        let named = |auth: &AuthMethod| format!("{auth:?}").eq_ignore_ascii_case(&raw.auth);
        let Some(auth) = methods.clone().find(named) else {
            let works: Vec<_> = methods.map(|auth| format!("{auth:?}")).collect();
            let works = works.join(" or ");
            return Err(wrong(
                name,
                &format!("auth: this sign-in method does not work here, use {works}"),
            ));
        };
        let spec = ConnectionSpec::parse(info.id, auth, &raw.settings).map_err(|fields| {
            let problems = fields
                .iter()
                .map(|(field, texts)| format!("{field}: {}", texts.join(" ")));
            wrong(name, &problems.collect::<Vec<_>>().join(" "))
        })?;
        let account = spec.default_account().cloned().ok_or_else(|| {
            wrong(
                name,
                "accountEmail: Missing required setting 'accountEmail'.",
            )
        })?;
        Ok(Connection {
            side,
            auth,
            spec,
            account,
        })
    }

    /// Exactly one pair, the two accounts of the connections. 08.1 takes more.
    pub fn scope(&self, from: &Connection, to: &Connection) -> Result<Scope, Failure> {
        let raw: RawScope = self.part("scope")?;
        let [pair] = &raw.pairs[..] else {
            let count = raw.pairs.len();
            return Err(wrong(
                "scope",
                &format!("pairs: exactly one pair of mailboxes is needed, here are {count}"),
            ));
        };
        for (name, address, connection) in [
            ("sourceMailbox", &pair.sourcemailbox, from),
            ("destMailbox", &pair.destmailbox, to),
        ] {
            if !connection
                .account
                .as_str()
                .eq_ignore_ascii_case(address.trim())
            {
                let side = if connection.side == Side::From {
                    "from"
                } else {
                    "to"
                };
                let problem =
                    format!("pairs: {name} must be the accountEmail of the settings in {side}");
                return Err(wrong("scope", &problem));
            }
        }
        let (since, before) = (moment("since", raw.since)?, moment("before", raw.before)?);
        if since
            .zip(before)
            .is_some_and(|(since, before)| since >= before)
        {
            return Err(wrong("scope", "since: must be earlier than before"));
        }
        let store_subjects = match self.0.get("storesubjects") {
            None => false,
            Some(_) => self.part("storesubjects")?,
        };
        Ok(Scope {
            is_batch: raw.isbatch,
            pairs: vec![Pair {
                source: from.account.clone(),
                dest: to.account.clone(),
                source_secret: None,
            }],
            include: paths("includeFolders", raw.includefolders)?,
            exclude: paths("excludeFolders", raw.excludefolders)?,
            since,
            before,
            store_subjects,
            keep_secrets_until: None,
            typed_for: None,
        })
    }

    fn part<T: DeserializeOwned>(&self, name: &str) -> Result<T, Failure> {
        let value = self.0.get(name).cloned();
        let value = value.ok_or_else(|| invalid(&format!("missing field `{name}`")))?;
        T::deserialize(value).map_err(|error| {
            // `invalid type: string "hunter2", expected a boolean`: only the end holds no value.
            let text = error.to_string();
            let safe = match text.rsplit_once(", expected ") {
                Some((_, expected)) => format!("expected {expected}"),
                None => text,
            };
            invalid(&format!("{name}: {safe}"))
        })
    }
}

/// For a person who looks for the file.
pub(crate) fn full(file: &Path) -> String {
    let full = std::path::absolute(file);
    full.unwrap_or_else(|_| file.to_owned())
        .display()
        .to_string()
}

/// `known`: in lower case, as `lowered` makes them.
fn only_known(at: &str, part: Option<&Map<String, Value>>, known: &[&str]) -> Result<(), Failure> {
    let mut keys = part.into_iter().flat_map(Map::keys);
    match keys.find(|key| !known.contains(&key.as_str())) {
        Some(key) => {
            let at = if at.is_empty() {
                at.to_owned()
            } else {
                format!("{at}.")
            };
            Err(Failure::config(format!(
                "Profile: {at}{key}: unknown field."
            )))
        }
        None => Ok(()),
    }
}

fn invalid(problem: &str) -> Failure {
    Failure::config(format!("Profile file is not valid JSON: {problem}"))
}

fn wrong(part: &str, problem: &str) -> Failure {
    let problem = problem.trim_end_matches('.');
    Failure::config(format!("Profile: {part}.{problem}."))
}

/// Any JSON, with every field of the file: `Value` keeps only the last of two with one name.
#[derive(Deserialize)]
#[serde(untagged)]
enum Node {
    Object(Fields),
    List(Vec<Node>),
    Other(Value),
}

struct Fields(Vec<(String, Node)>);

impl<'de> Deserialize<'de> for Fields {
    fn deserialize<D: Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        input.deserialize_map(FieldsVisitor)
    }
}

struct FieldsVisitor;

impl<'de> Visitor<'de> for FieldsVisitor {
    type Value = Fields;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Fields, A::Error> {
        let mut fields = Vec::new();
        while let Some(field) = map.next_entry()? {
            fields.push(field);
        }
        Ok(Fields(fields))
    }
}

/// Names match in any letter case, except those of `settings`: the connectors know only one spelling.
/// A name that stands twice is refused everywhere: one of the two would be lost without a word.
fn lowered(node: Node, in_settings: bool) -> Result<Value, Failure> {
    let fields = match node {
        Node::Object(Fields(fields)) => fields,
        Node::List(items) => {
            return items
                .into_iter()
                .map(|item| lowered(item, in_settings))
                .collect();
        }
        Node::Other(value) => return Ok(value),
    };
    let (mut object, mut seen) = (Map::new(), BTreeSet::new());
    for (name, node) in fields {
        let lower = name.to_lowercase();
        if !seen.insert(lower.clone()) {
            return Err(Failure::config(format!(
                "Profile: {name}: this field stands twice."
            )));
        }
        let value = lowered(node, in_settings || lower == "settings")?;
        object.insert(if in_settings { name } else { lower }, value);
    }
    Ok(Value::Object(object))
}

/// A day begins at midnight UTC. A time without its zone is refused: cut to a day it would leave mail behind.
fn moment(name: &str, text: Option<String>) -> Result<Option<OffsetDateTime>, Failure> {
    let Some(text) = text else { return Ok(None) };
    let read = |text: &str| OffsetDateTime::parse(text, &Rfc3339);
    let moment = read(&text).or_else(|_| read(&format!("{text}T00:00:00Z")));
    let problem =
        "use a day such as 2026-01-31 or a time with its zone such as 2026-01-31T08:00:00Z";
    moment
        .map(Some)
        .map_err(|_| wrong("scope", &format!("{name}: {problem}")))
}

fn paths(name: &str, given: Option<Value>) -> Result<Vec<FolderPath>, Failure> {
    let refused = |problem| wrong("scope", &format!("{name}: {problem}"));
    let given = given.map_or(Ok(Vec::new()), Vec::<RawPath>::deserialize);
    let given = given.map_err(|_| {
        refused("expected a list, each folder a list of names or a text such as Projects/2024")
    })?;
    let paths = given.into_iter().map(|path| {
        let names = match path {
            RawPath::List(names) => names,
            RawPath::Text(text) => text.split('/').map(str::to_owned).collect(),
        };
        if names.is_empty() || names.iter().any(String::is_empty) {
            return Err(refused("a folder has an empty name"));
        }
        // PostgreSQL takes no NUL.
        if names.iter().any(|name| name.contains('\0')) {
            return Err(refused("a folder name holds a NUL character"));
        }
        Ok(FolderPath(names))
    });
    paths.collect()
}
