//! The folders of one mailbox. One tree serves the list, `ensure_folder`, and later write and lookup.

use std::collections::HashMap;

use emaigrator_core::{
    ErrorClass, Folder, FolderPath, FolderRole, MailError, known_role, lower, standard_folder,
};
use reqwest::Method;
use serde::Deserialize;
use serde_json::json;
use tokio::time::Instant;
use unicode_normalization::UnicodeNormalization as _;

use super::{Body, GraphMailbox, encode, no_answer, read};
use crate::http::NoAnswer;

/// The fixed names of Microsoft, the same in every language.
const STANDARD: [(&str, FolderRole); 8] = [
    ("inbox", FolderRole::Inbox),
    ("sentitems", FolderRole::Sent),
    ("drafts", FolderRole::Drafts),
    ("deleteditems", FolderRole::Trash),
    ("junkemail", FolderRole::Junk),
    ("archive", FolderRole::Archive),
    ("outbox", FolderRole::Outbox),
    // Mail for the person that Microsoft 365 held for less important. It hides the folder.
    ("clutter", FolderRole::None),
];

/// Pages of one list, and levels of folders. Microsoft allows 100 and 300, so more is an endless answer.
const TOO_MANY: usize = 1000;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Item {
    #[serde(rename = "@odata.type")]
    kind: Option<String>,
    id: String,
    display_name: Option<String>,
    child_folder_count: Option<i64>,
    total_item_count: Option<i64>,
    is_hidden: Option<bool>,
}

#[derive(Deserialize)]
pub(super) struct Page<T> {
    pub value: Vec<T>,
    #[serde(rename = "@odata.nextLink")]
    pub next_link: Option<String>,
}

struct Node {
    /// `native` is the id. `count` is from the moment the tree was read.
    folder: Folder,
    may_have_children: bool,
}

pub(super) struct Tree {
    /// The first one is the root, which no list shows. A parent stands before its children.
    nodes: Vec<Node>,
    by_id: HashMap<String, usize>,
    /// By parent and name in lower case. Never a joined text: a name may hold a `/`.
    by_name: HashMap<(usize, String), usize>,
    /// A test of the connection asks nothing after this. `None`: a run, which reads everything.
    stop: Option<Instant>,
    /// Something was not asked, so a folder may be missing. Such a tree is never kept.
    partial: bool,
}

fn root() -> Folder {
    Folder {
        path: FolderPath::default(),
        native: "msgfolderroot".into(),
        role: FolderRole::None,
        selectable: false,
        hidden: false,
        count: None,
    }
}

impl Tree {
    fn new() -> Self {
        Self {
            nodes: vec![Node {
                folder: root(),
                may_have_children: true,
            }],
            by_id: HashMap::new(),
            by_name: HashMap::new(),
            stop: None,
            partial: false,
        }
    }

    fn out_of_time(&mut self) -> bool {
        let late = self.stop.is_some_and(|stop| Instant::now() >= stop);
        self.partial |= late;
        late
    }

    /// All but the root.
    pub(super) fn folders(&self) -> Vec<Folder> {
        let below = self.nodes[1..].iter();
        below.map(|node| node.folder.clone()).collect()
    }

    /// A known id stays where it is, so a folder that names itself as its child ends the walk.
    fn add(&mut self, parent: usize, item: Item) -> usize {
        if let Some(&known) = self.by_id.get(&item.id) {
            return known;
        }
        let at = self.nodes.len();
        let name = item.display_name.filter(|name| !name.is_empty());
        let name = name.unwrap_or_else(|| "(unnamed)".into());
        // The database refuses U+0000. Before the index, so that the name shown finds its folder.
        let name = name.replace('\0', "\u{FFFD}");
        self.by_id.insert(item.id.clone(), at);
        self.by_name.entry((parent, lower(&name))).or_insert(at);
        let mut path = self.nodes[parent].folder.path.clone();
        path.0.push(name);
        self.nodes.push(Node {
            folder: Folder {
                path,
                native: item.id,
                role: FolderRole::None,
                selectable: true,
                hidden: item.is_hidden.unwrap_or(false),
                count: item.total_item_count.and_then(|n| u64::try_from(n).ok()),
            },
            may_have_children: item.child_folder_count != Some(0),
        });
        at
    }

    fn child(&self, parent: usize, name: &str) -> Option<usize> {
        self.by_name.get(&(parent, lower(name))).copied()
    }

    /// For a name the server says is taken, and only then: the one child that it may hold for equal.
    fn similar_child(&self, parent: usize, name: &str) -> Option<usize> {
        let name = loose(name);
        let mut fitting = self
            .by_name
            .iter()
            .filter(|((above, _), _)| *above == parent)
            .map(|(_, &at)| at)
            .filter(|&at| loose(self.nodes[at].folder.path.name()) == name);
        let one = fitting.next()?;
        // One folder can stand there under several names.
        fitting.all(|at| at == one).then_some(one)
    }

    /// Takes back all that was added from `first` on.
    fn forget_from(&mut self, first: usize) {
        self.nodes.truncate(first);
        self.by_id.retain(|_, at| *at < first);
        self.by_name.retain(|_, at| *at < first);
    }

    /// Where a path begins: the mailbox's own folder of that role and the segments it takes, or the root.
    fn start(&self, path: &FolderPath) -> (usize, usize) {
        let (role, length) = standard_folder(path);
        if role == FolderRole::None {
            return (0, 0);
        }
        let find = |wanted: &dyn Fn(&Folder) -> bool| {
            let at = self.nodes.iter().position(|node| wanted(&node.folder));
            at.map(|at| (at, length))
        };
        // Without a folder of that role, as with `archive`, all names of the role still mean one folder.
        let shown = |at: &usize| !self.nodes[*at].folder.hidden;
        // The folder that the server gives for the role is taken as it is, also a hidden one.
        find(&|folder| folder.role == role)
            .or_else(|| {
                let child = self.child(0, &path.0[length - 1]).filter(shown);
                child.map(|at| (at, length))
            })
            .or_else(|| {
                find(&|folder| {
                    let is_top = folder.path.depth() == 1 && !folder.hidden;
                    is_top && known_role(folder.path.name()) == role
                })
            })
            .unwrap_or((0, 0))
    }
}

/// Composed and decomposed accents are one, and `Σ` at the end of a word is `ς`. The server may
/// also keep a name without the spaces around it.
fn loose(name: &str) -> String {
    name.trim().nfc().collect::<String>().to_lowercase()
}

/// The address of the folders directly below one folder.
fn children_of(folder: &Folder) -> String {
    if folder.path.depth() == 0 {
        "/mailFolders".into()
    } else {
        format!("/mailFolders/{}/childFolders", encode(&folder.native))
    }
}

/// The server does not know this id any more. `unknown`: the body with the code broke off.
pub(super) fn is_lost(error: &MailError) -> bool {
    let codes = ["graph:404:ErrorItemNotFound", "graph:404:unknown"];
    error.class == ErrorClass::Rejected && codes.contains(&error.code.as_str())
}

/// A folder of that name is there already (GRAPH-21).
fn is_clash(error: &MailError) -> bool {
    let code = error.code.as_str().to_ascii_lowercase();
    code.starts_with("graph:409:") || code.ends_with(":errorfolderexists")
}

/// What every mailbox has was not found, so the mailbox is not there.
fn of_the_mailbox(mut error: MailError) -> MailError {
    if error.code.as_str().starts_with("graph:404:") {
        error.class = ErrorClass::Fatal;
    }
    error
}

impl GraphMailbox {
    pub async fn list_folders(&self) -> Result<Vec<Folder>, MailError> {
        let mut kept = self.tree.lock().await;
        Ok(self.loaded(&mut kept).await?.folders())
    }

    /// For a test of the connection: the folders that can be read before `stop`, and whether those
    /// are all. They are not kept: a run reads everything.
    pub(crate) async fn folders_until(
        &self,
        stop: Instant,
    ) -> Result<(Vec<Folder>, bool), MailError> {
        let tree = self.read_tree(Some(stop)).await?;
        Ok((tree.folders(), !tree.partial))
    }

    /// Finds or makes the folder and its parents. Asking twice gives the same id.
    pub async fn ensure_folder(&self, path: &FolderPath) -> Result<Folder, MailError> {
        if path.depth() == 0 {
            return Ok(root());
        }
        // Locked until the end, so that two calls never make one folder twice.
        let mut kept = self.tree.lock().await;
        let done = self
            .ensure_in(self.loaded(&mut kept).await?, path, false)
            .await;
        match done {
            // Somebody changed the folders since the tree was read.
            Err(error) if is_lost(&error) || is_clash(&error) => {
                *kept = None;
                self.ensure_in(self.loaded(&mut kept).await?, path, true)
                    .await
            }
            done => done,
        }
    }

    async fn loaded<'a>(&self, kept: &'a mut Option<Tree>) -> Result<&'a mut Tree, MailError> {
        let tree = match kept.take() {
            Some(tree) => tree,
            None => self.read_tree(None).await?,
        };
        Ok(kept.insert(tree))
    }

    pub(super) async fn read_tree(&self, stop: Option<Instant>) -> Result<Tree, MailError> {
        match self.walk(stop).await {
            // A folder was deleted during the walk.
            Err(error) if is_lost(&error) => self.walk(stop).await,
            walked => walked,
        }
    }

    /// Whether the mailbox shows a folder of that id. The folders are read again before a "no",
    /// because the user may have made one.
    pub(super) async fn has_folder(&self, id: &str) -> Result<bool, MailError> {
        let mut kept = self.tree.lock().await;
        kept.take_if(|tree| !tree.by_id.contains_key(id));
        Ok(self.loaded(&mut kept).await?.by_id.contains_key(id))
    }

    async fn walk(&self, stop: Option<Instant>) -> Result<Tree, MailError> {
        let mut tree = Tree::new();
        tree.stop = stop;
        let mut standard = Vec::new();
        for (name, role) in STANDARD {
            if tree.out_of_time() {
                break;
            }
            let path = format!(
                "/mailFolders/{name}?$select=id,displayName,parentFolderId,childFolderCount"
            );
            match self.call(Method::GET, &path, Body::Empty).await {
                Ok(reply) => standard.push((role, read::<Item>(&reply)?)),
                // Not every mailbox has every one of them, but each has an inbox. `clutter` is no
                // longer offered, so any refusal means that there is none.
                Err(error) if role != FolderRole::Inbox && is_lost(&error) => {}
                Err(error) if role == FolderRole::None && error.class == ErrorClass::Rejected => {}
                Err(error) => return Err(of_the_mailbox(error)),
            }
        }
        let top = self.read_children(&mut tree, 0).await;
        top.map_err(of_the_mailbox)?;
        let mut next = 1;
        self.read_below(&mut tree, &mut next).await?;
        for (role, item) in standard {
            // Added at the top when no list showed it: without it a second inbox would be made.
            let at = tree.add(0, item);
            let folder = &mut tree.nodes[at].folder;
            // One folder can have two of the names. The inbox comes first and stays the inbox.
            if folder.role == FolderRole::None {
                folder.role = role;
            }
            if role == FolderRole::None {
                folder.hidden = false;
            }
        }
        self.read_below(&mut tree, &mut next).await?;
        Ok(tree)
    }

    /// Reads the children of every folder from `next` on, also of those it finds.
    async fn read_below(&self, tree: &mut Tree, next: &mut usize) -> Result<(), MailError> {
        while let Some(node) = tree.nodes.get(*next) {
            if node.may_have_children {
                self.read_children(tree, *next).await?;
            }
            *next += 1;
        }
        Ok(())
    }

    async fn read_children(&self, tree: &mut Tree, parent: usize) -> Result<(), MailError> {
        let folder = &tree.nodes[parent].folder;
        let mut path = format!(
            "{}?includeHiddenFolders=true&$top=100&$select=id,displayName,parentFolderId,childFolderCount,totalItemCount,isHidden",
            children_of(folder)
        );
        if folder.path.depth() < TOO_MANY {
            for _ in 0..TOO_MANY {
                // Between two requests, so that a server that hangs is still named as one.
                if tree.out_of_time() {
                    return Ok(());
                }
                let page: Page<Item> = read(&self.call(Method::GET, &path, Body::Empty).await?)?;
                for item in page.value {
                    // A saved search is no place for mail.
                    if item.kind.as_deref() != Some("#microsoft.graph.mailSearchFolder") {
                        tree.add(parent, item);
                    }
                }
                match page.next_link {
                    Some(link) => path = link,
                    None => return Ok(()),
                }
            }
        }
        Err(no_answer(NoAnswer::Lost))
    }

    /// Reads the children of a known folder again, and all that is below the new ones. After an
    /// error the tree is as before, because a new folder without its children would stay so.
    async fn read_new_children(&self, tree: &mut Tree, parent: usize) -> Result<(), MailError> {
        let first = tree.nodes.len();
        let mut next = first;
        let mut done = self.read_children(tree, parent).await;
        if done.is_ok() {
            done = self.read_below(tree, &mut next).await;
        }
        if done.is_err() {
            tree.forget_from(first);
        }
        done
    }

    /// `is_fresh`: the tree was just read, so a name that is taken but in no list belongs to something that is no place
    /// for mail, such as the calendar. Then the mail goes beside it.
    async fn ensure_in(
        &self,
        tree: &mut Tree,
        path: &FolderPath,
        is_fresh: bool,
    ) -> Result<Folder, MailError> {
        let (mut at, length) = tree.start(path);
        for wanted in &path.segments()[length..] {
            let (parent, mut name) = (at, wanted.clone());
            at = loop {
                let child = match tree.child(at, &name) {
                    Some(child) => child,
                    None => match self.create(tree, at, &name).await {
                        Err(error) if is_fresh && is_clash(&error) && name == *wanted => {
                            name.push('_');
                            continue;
                        }
                        made => made?,
                    },
                };
                // Outlook does not show it, so nobody would find the mail.
                if !tree.nodes[child].folder.hidden {
                    break child;
                }
                name.push('_');
            };
            // Else each folder below it would ask for the taken name again.
            tree.by_name.entry((parent, lower(wanted))).or_insert(at);
        }
        Ok(tree.nodes[at].folder.clone())
    }

    async fn create(&self, tree: &mut Tree, parent: usize, name: &str) -> Result<usize, MailError> {
        let path = children_of(&tree.nodes[parent].folder);
        let body = Body::Json(json!({ "displayName": name }));
        let at = match self.call(Method::POST, &path, body).await {
            // Nobody asked for a hidden one. Else a server that always says so would get folders without end.
            Ok(reply) => {
                let made = read::<Item>(&reply)?;
                let is_hidden = None;
                tree.add(parent, Item { is_hidden, ..made })
            }
            Err(error) if is_clash(&error) => {
                self.read_new_children(tree, parent).await?;
                let found = tree.child(parent, name);
                let found = found.or_else(|| tree.similar_child(parent, name));
                found.ok_or(error)?
            }
            Err(error) => return Err(error),
        };
        // Also under the name asked for, which the server may have changed.
        tree.by_name.insert((parent, lower(name)), at);
        Ok(at)
    }
}
