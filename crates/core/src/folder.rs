//! Folder paths, folder roles and the one scope filter.

use std::{fmt, sync::LazyLock};

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::lower;

/// Ordered segments. Stored and sent as a JSON list, never as joined text (CORE-NEW-8).
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Debug, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(transparent)]
pub struct FolderPath(pub Vec<String>);
impl FolderPath {
    pub fn segments(&self) -> &[String] {
        &self.0
    }
    pub fn name(&self) -> &str {
        self.0.last().map_or("", String::as_str)
    }
    pub fn depth(&self) -> usize {
        self.0.len()
    }
}
/// Joined with `/`, for people and logs only.
impl fmt::Display for FolderPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0.join("/"))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FolderRole {
    Inbox,
    Sent,
    Drafts,
    Trash,
    Junk,
    Archive,
    Outbox,
    All,
    Flagged,
    Important,
    None,
}

/// The one table of known folder names in any language, any letter case. For a server that gives no role.
pub fn known_role(name: &str) -> FolderRole {
    match lower(name.trim()).as_str() {
        "inbox"
        | "posteingang"
        | "boîte de réception"
        | "bandeja de entrada"
        | "posta in arrivo"
        | "caixa de entrada"
        | "postvak in" => FolderRole::Inbox,
        "sent"
        | "sent items"
        | "sent mail"
        | "sent messages"
        | "gesendet"
        | "gesendete elemente"
        | "envoyés"
        | "éléments envoyés"
        | "enviados"
        | "elementos enviados"
        | "posta inviata"
        | "itens enviados"
        | "verzonden"
        | "verzonden items" => FolderRole::Sent,
        "draft" | "drafts" | "entwürfe" | "brouillons" | "borradores" | "bozze" | "rascunhos"
        | "concepten" => FolderRole::Drafts,
        "trash"
        | "bin"
        | "deleted"
        | "deleted items"
        | "deleted messages"
        | "gelöscht"
        | "gelöschte elemente"
        | "papierkorb"
        | "corbeille"
        | "éléments supprimés"
        | "papelera"
        | "elementos eliminados"
        | "cestino"
        | "elementi eliminati"
        | "lixeira"
        | "itens excluídos"
        | "prullenbak"
        | "verwijderde items" => FolderRole::Trash,
        "junk"
        | "junk email"
        | "junk e-mail"
        | "junk-e-mail"
        | "spam"
        | "courrier indésirable"
        | "pourriels"
        | "correo electrónico no deseado"
        | "posta indesiderata"
        | "lixo eletrônico"
        | "ongewenste e-mail" => FolderRole::Junk,
        "archive" | "archivio" => FolderRole::Archive,
        "outbox" => FolderRole::Outbox,
        _ => FolderRole::None,
    }
}

/// The standard folder a path begins with, and how many segments that takes: 1, or 2 after `[Gmail]` or `[Google Mail]`.
/// `(None, 0)`: an ordinary folder, also `Archive` and `Outbox` below `[Gmail]`, which Gmail does not have.
/// The collision check and every destination ask it, so they agree on which folders are one.
pub fn standard_folder(path: &FolderPath) -> (FolderRole, usize) {
    let (name, length) = match path.segments() {
        [top, name, ..] if ["[gmail]", "[google mail]"].contains(&lower(top.trim()).as_str()) => {
            (name, 2)
        }
        [name, ..] => (name, 1),
        [] => return (FolderRole::None, 0),
    };
    match known_role(name) {
        FolderRole::None => (FolderRole::None, 0),
        FolderRole::Archive | FolderRole::Outbox if length == 2 => (FolderRole::None, 0),
        role => (role, length),
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Folder {
    pub path: FolderPath,
    /// The server's own name or id. Only the connector that made it reads it.
    pub native: String,
    pub role: FolderRole,
    pub selectable: bool,
    pub hidden: bool,
    pub count: Option<u64>,
}

/// An entry takes its folder and all below it, any letter case, include first, then exclude. An empty list means no
/// filter. (CORE-25 took the exact path only: a list with `Projects` left the mail of `Projects/2024` behind.)
/// The only scope filter: pre-flight, copy, reconcile and verify all call it (G-21).
pub fn in_scope(path: &FolderPath, include: &[FolderPath], exclude: &[FolderPath]) -> bool {
    let listed = |list: &[FolderPath]| {
        list.iter().any(|entry| {
            // An entry without a name would take every folder.
            (1..=path.depth()).contains(&entry.depth())
                && entry
                    .segments()
                    .iter()
                    .zip(path.segments())
                    .all(|(a, b)| lower(a) == lower(b))
        })
    };
    (include.is_empty() || listed(include)) && !listed(exclude)
}

/// Whether a name holds a character that breaks a line, cannot be seen or turns the text after it around, or shows
/// nothing at all. Joiners, direction marks and variation selectors are allowed, because people have them in names.
pub fn has_unseen(name: &str) -> bool {
    static UNSEEN: LazyLock<Option<Regex>> = LazyLock::new(|| {
        let anywhere =
            r"[\p{Cc}\p{Zl}\p{Zp}\x{200B}\x{2060}\x{FEFF}\x{202A}-\x{202E}\x{2066}-\x{2069}]";
        // The last one is the empty pattern of Braille.
        let nothing = r"\A[\s\p{Default_Ignorable_Code_Point}\x{2800}]*\z";
        Regex::new(&format!("{anywhere}|{nothing}")).ok()
    });
    UNSEEN.as_ref().is_none_or(|unseen| unseen.is_match(name))
}
