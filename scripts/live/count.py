#!/usr/bin/env python3
"""Counts the mail on both sides of the recorded run, and shares no code with the program.

  count.py make --test-mailbox [--set NAME]   put invented mail into the old test mailbox
  count.py source                             count that mailbox, over IMAP, and change nothing
  count.py dest                               count the Microsoft 365 mailbox, over Graph
  count.py compare                            say what is missing and what is there too often
  count.py look                               write 20 messages of `make` as a page, to compare by eye

Exit code: 0 good, 1 `compare` found a difference, 2 wrong use or a missing variable, 3 no result.
For `compare` it is also good when only the one draft is left that the kill of the run can leave.

It needs Python 3.9 or later and nothing else. The variables are the `LIVE_*` ones of `env.example`.
The old mailbox is at WorkMail (`LIVE_WORKMAIL_*`) or at another IMAP server (`LIVE_IMAP_*`), never both.
`LIVE_DIR` is a folder of mode 0700 outside every repository. The files in it hold folder names, so
they stay there. The terminal shows numbers and `folder-NN` only. `compare.json` has the names, and each
message that is missing, extra or different, with the id that `report.csv` gives it. `stopped.json`
names the folder of a stop.

`make` can be started again after a stop: it puts in what is not there yet.

Only for tests, and only for servers on this computer:
  COUNT_TEST_IMAP    localhost:PORT in place of WorkMail
  COUNT_TEST_GRAPH   http://127.0.0.1:PORT or https://localhost:PORT in place of Microsoft 365
  COUNT_TEST_CA      the file with the authority of their certificates
"""
import base64
import collections
import contextlib
import datetime
import email.parser
import email.policy
import email.utils
import hashlib
import html
import http.client
import imaplib
import json
import os
import pathlib
import random
import re
import ssl
import stat
import sys
import time
import unicodedata
import urllib.error
import urllib.parse
import urllib.request

# The sets of `make`. Each row: folder, messages, how many of them have an attachment, and the bytes
# of the smallest and of the largest one. A parent stands before its children.
SETS = {
    "main": [  # 12 folders, 2,000 messages, 200 attachments
        (("INBOX",), 120, 40, 10_000, 10_000_000),
        (("Projekte",), 60, 20, 10_000, 10_000_000),
        (("Projekte", "2024"), 90, 20, 10_000, 10_000_000),
        (("Projekte", "2024", "Angebote"), 45, 15, 10_000, 10_000_000),
        (("Projekte", "2025"), 80, 20, 10_000, 10_000_000),
        (("Projekte", "2025", "Rechnungen März"), 55, 15, 10_000, 10_000_000),
        (("Grüße",), 40, 5, 10_000, 10_000_000),
        (("Grüße", "Österreich"), 25, 5, 10_000, 10_000_000),
        (("Version 1.2",), 35, 10, 10_000, 10_000_000),
        (("Rundbriefe",), 1200, 20, 10_000, 10_000_000),
        (("Reisen",), 150, 20, 10_000, 10_000_000),
        (("Reisen", "Belege"), 100, 10, 10_000, 10_000_000),
    ],
    # One message of about 37,000,000 bytes. The server may refuse it: that is a result too.
    "large": [(("large",), 1, 1, 27_000_000, 27_000_000)],
    # For the pass with 5 new messages.
    "later": [(("later",), 5, 0, 0, 0)],
}
DEFAULT_SETS = ("main", "large")
LEFT_OUT = "large"  # has a run of its own, so `compare` leaves it out

REGIONS = ("us-east-1", "us-west-2", "eu-west-1")
# The standard folders under the names that mail servers and programs give them, in lower case. A name
# that is not here is an ordinary folder.
ROLES = {name: role for role, names in {
    "inbox": ["inbox"],
    "sentitems": [
        "sent", "sent items", "sent messages", "sent mail", "gesendet", "gesendete elemente", "envoyés",
        "éléments envoyés", "enviados", "elementos enviados", "posta inviata", "verzonden", "verzonden items",
        "itens enviados"],
    "drafts": ["drafts", "draft", "entwürfe", "brouillons", "borradores", "bozze", "concepten", "rascunhos"],
    "deleteditems": [
        "trash", "bin", "deleted items", "deleted messages", "deleted", "papierkorb", "gelöscht", "gelöschte elemente",
        "corbeille", "éléments supprimés", "papelera", "elementos eliminados", "cestino", "prullenbak",
        "verwijderde items", "lixeira", "itens excluídos"],
    "junkemail": [
        "junk", "junk email", "junk e-mail", "junk-e-mail", "junk mail", "spam", "courrier indésirable",
        "posta indesiderata", "ongewenste e-mail", "lixo eletrônico"],
}.items() for name in names}
CHUNK = 200  # messages in one FETCH
WAITS = [1, 2, 5, 10, 30]  # seconds between the tries of one request
TIMEOUT = 300


class Stop(Exception):
    """No result. The text is ours: never a word of a server, a name or an address."""

    def __init__(self, text, code=3):
        super().__init__(text)
        self.code = code


def need(name):
    value = os.environ.get(name)
    if not value:
        raise Stop(f"missing variable: {name}", 2)
    return value


def code_of(text):
    """The response code of an IMAP answer, for example [OVERQUOTA]. The words after it stay unsaid."""
    found = re.search(r"\[([A-Z][A-Z-]{1,30})[\] ]", str(text))
    return f" [{found[1]}]" if found else ""


# ---- The folder LIVE_DIR


def live_dir():
    folder = pathlib.Path(need("LIVE_DIR"))
    if not folder.is_absolute() or not folder.is_dir():
        raise Stop("LIVE_DIR is no folder with a full path: make it with mkdir -m 700", 2)
    folder = folder.resolve()
    if stat.S_IMODE(folder.stat().st_mode) != 0o700:
        raise Stop("LIVE_DIR can be read by others: chmod 700", 2)
    if any((above / ".git").exists() for above in (folder, *folder.parents)):
        raise Stop("LIVE_DIR is inside a repository: take another folder", 2)
    # It belongs to the command before this one.
    (folder / "stopped.json").unlink(missing_ok=True)
    return folder


def save(folder, name, content):
    write(folder, name, json.dumps(content, ensure_ascii=False, indent=1))


def write(folder, name, text):
    new = folder / (name + ".new")
    new.unlink(missing_ok=True)
    with open(os.open(new, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600), "w", encoding="utf-8") as file:
        file.write(text)
    os.replace(new, folder / name)


def load(folder, name, command):
    try:
        return json.loads((folder / name).read_text(encoding="utf-8"))
    except FileNotFoundError:
        raise Stop(f"{name} is missing: run count.py {command}, and look whether it ended well") from None


@contextlib.contextmanager
def naming(folder, *names):
    """A stop in here writes these names into a private file, and says only which file."""
    try:
        yield
    except Stop as stop:
        save(folder, "stopped.json", {"when": now(), "what": str(stop), "folders": names})
        stop.args = (f"{stop}. stopped.json in LIVE_DIR names the folder",)
        raise


def now():
    return datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%d %H:%M:%S UTC")


# ---- What both sides have in common


def key_of(path, role):
    """Two folders with one key are partners. Accents count the same in both forms."""
    first = "*" + role if role else path[0]
    return tuple(unicodedata.normalize("NFC", name) for name in (first, *path[1:]))


def source_key(path):
    return key_of(path, ROLES.get(unicodedata.normalize("NFC", path[0].strip().lower())))


def is_left_out(path):
    return path[0].lower() == LEFT_OUT


def trimmed(message_id):
    return " ".join(str(message_id or "").split())


def shown(message_id, subject):
    """The Message-ID as `report.csv` writes it, or the subject. Only for the private files."""
    text = trimmed(message_id).strip("<>") or f"subject: {subject or ''}"
    return text.encode("utf-8", "replace").decode()


def fingerprint(message_id):
    """The SHA-256 of the trimmed Message-ID, or None without one."""
    text = trimmed(message_id)
    return hashlib.sha256(text.encode("utf-8", "backslashreplace")).hexdigest() if text else None


def test_server(variable):
    """The address from a test variable, never one outside this computer."""
    value = os.environ.get(variable)
    if not value:
        return None
    if urllib.parse.urlsplit(value if "//" in value else "//" + value).hostname not in ("localhost", "127.0.0.1"):
        raise Stop(f"{variable} is for servers on this computer only", 2)
    print(f"TEST: {variable} is set, this is not the real server")
    return value


def tls(is_test, own_authority=None):
    # The authority of the tests is never trusted for a real server.
    return ssl.create_default_context(cafile=os.environ.get("COUNT_TEST_CA") if is_test else own_authority)


# ---- IMAP


OLD_MAILBOX = {"LIVE_WORKMAIL": ("REGION", "ACCOUNT", "PASSWORD"), "LIVE_IMAP": ("HOST", "ACCOUNT", "PASSWORD")}


def old_mailbox():
    """Which of the two groups of variables is filled in: exactly one."""
    names = {group: [f"{group}_{part}" for part in parts] for group, parts in OLD_MAILBOX.items()}
    used = [group for group in names if any(os.environ.get(name) for name in names[group])]
    if len(used) != 1:
        raise Stop(f"{'both old mailboxes are' if used else 'no old mailbox is'} filled in. Fill in exactly one group: "
                   + ", or ".join(", ".join(group) for group in names.values()), 2)
    return used[0]


def sign_in():
    group = old_mailbox()
    account, password = need(f"{group}_ACCOUNT"), need(f"{group}_PASSWORD")
    if group == "LIVE_WORKMAIL":
        region = need("LIVE_WORKMAIL_REGION")
        if region not in REGIONS:
            raise Stop("LIVE_WORKMAIL_REGION is none of " + ", ".join(REGIONS), 2)
        test = test_server("COUNT_TEST_IMAP")
        host, port = test.rsplit(":", 1) if test else (f"imap.mail.{region}.awsapps.com", 993)
        context = tls(test)
        print("old mailbox: at WorkMail")
    else:
        host, port = need("LIVE_IMAP_HOST"), os.environ.get("LIVE_IMAP_PORT") or "993"
        if not re.fullmatch("[0-9]{1,5}", port) or not 0 < int(port) < 65536:
            raise Stop("LIVE_IMAP_PORT is no number from 1 to 65535", 2)
        try:
            context = tls(None, os.environ.get("LIVE_IMAP_CA_FILE") or None)
        except OSError:
            raise Stop("LIVE_IMAP_CA_FILE cannot be read as a file of certificates", 2) from None
        print("old mailbox: at the server of LIVE_IMAP_HOST")

    def connect():
        try:
            server = imaplib.IMAP4_SSL(host, int(port), ssl_context=context, timeout=TIMEOUT)
        except (OSError, imaplib.IMAP4.error) as error:
            raise Stop(f"IMAP: no connection ({type(error).__name__})") from None
        ask(server, "sign-in", server.authenticate, "PLAIN", lambda _: f"\0{account}\0{password}".encode())
        return server

    return connect


class Lost(Stop):
    """The connection ended, so nobody knows whether the last command was done."""


class Refused(Stop):
    pass


def ask(server, what, command, *args):
    """The data of an answer. NO and BAD are errors here, never an empty answer."""
    try:
        kind, data = command(*args)
    except (imaplib.IMAP4.abort, OSError) as error:
        raise Lost(f"IMAP: the connection ended at {what} ({type(error).__name__})") from None
    except imaplib.IMAP4.error as error:
        raise Refused(f"IMAP: {what} was refused{code_of(error)}") from None
    if kind != "OK":
        raise Refused(f"IMAP: {what} was refused{code_of(data)}")
    return data


def from_utf7(name):
    def part(found):
        code = found[1].replace(",", "/")
        return base64.b64decode(code + "=" * (-len(code) % 4)).decode("utf-16-be") if code else "&"

    return re.sub("&([^-]*)-", part, name.decode("utf-8"))


def to_utf7(name):
    def part(found):
        if found[0] == "&":
            return "&-"
        code = base64.b64encode(found[0].encode("utf-16-be")).decode().rstrip("=")
        return "&" + code.replace("/", ",") + "-"

    return re.sub("&|[^ -~]+", part, name).encode()


def quoted(name):
    return b'"' + name.replace(b"\\", b"\\\\").replace(b'"', b'\\"') + b'"'


def list_folders(server, private):
    """(path, name on the wire, whether it can hold mail) of every folder. Every line must be read."""
    found = {}
    for line in ask(server, "the folder list", server.list, '""', '"*"'):
        literal = None
        if isinstance(line, tuple):
            line, literal = line
        if not line:
            continue  # None: no folder. Empty: the end of a line with a literal.
        parts = re.fullmatch(rb'\(([^)]*)\) (?:"(\\?.)"|NIL) (.+)', line, re.S)
        if not parts:
            raise Stop("IMAP: a line of the folder list cannot be read")
        name = literal if literal is not None else parts[3]
        if literal is None and name.startswith(b'"'):
            name = re.sub(rb"\\(.)", rb"\1", name[1:-1])
        separator = parts[2][-1:].decode() if parts[2] else None
        try:
            text = from_utf7(name)
        except ValueError:
            raise Stop("IMAP: a folder name cannot be read") from None
        path = [part for part in text.split(separator) if part] if separator else [text]
        if not path:
            continue  # the root
        holds_mail = not {b"\\noselect", b"\\nonexistent"} & set(parts[1].lower().split())
        # INBOX is one folder, however often and in whatever case it is listed.
        same = ("inbox",) if text.lower() == "inbox" else tuple(path)
        if same in found and same != ("inbox",) and found[same][1] != name:
            with naming(private, *(wire.decode("utf-8", "replace") for wire in (found[same][1], name))):
                raise Stop("IMAP: two folders have the same path. Rename one of them at the source, then start again")
        if same not in found or holds_mail and not found[same][2]:
            found[same] = (path, name, holds_mail)
    if not found:
        raise Stop("IMAP: the folder list is empty")
    return list(found.values())


def read_folder(server, name):
    """[fingerprint, flags, bytes, received, id or subject] of every message, or an error: never a part of them."""
    exists = int(ask(server, "opening a folder", lambda: server.select(quoted(name), readonly=True))[-1])
    uids = b" ".join(line for line in ask(server, "SEARCH", server.uid, "SEARCH", "ALL") if line).split()
    if len(set(uids)) != exists or len(uids) != exists:
        raise Stop("IMAP: a folder says one number and lists another. If mail came in just now, start again")
    messages = {}
    for at in range(0, len(uids), CHUNK):
        asked = b",".join(uids[at:at + CHUNK]).decode()
        items = "(UID FLAGS INTERNALDATE RFC822.SIZE BODY.PEEK[HEADER])"
        for text, header in answers(ask(server, "FETCH", server.uid, "FETCH", asked, items)):
            uid, size = re.search(rb"\bUID (\d+)", text), re.search(rb"\bRFC822\.SIZE (\d+)", text)
            flags, date = re.search(rb"\bFLAGS \(([^)]*)\)", text), re.search(rb'\bINTERNALDATE "([^"]+)"', text)
            if not (uid and size and flags and date):
                raise Stop("IMAP: an answer to FETCH has a part missing")
            head = email.parser.BytesHeaderParser().parsebytes(header)
            message_id = head.get("Message-ID")
            # Recent says something about sessions, not about the message.
            flags = sorted(set(flags[1].decode("ascii", "replace").split()) - {"\\Recent"})
            messages[uid[1]] = [fingerprint(message_id), flags, int(size[1]), received(date[1].decode()),
                                shown(message_id, head.get("Subject"))]
    if set(messages) != set(uids):
        raise Stop("IMAP: FETCH left out a message. If mail was deleted just now, start again")
    return [messages[uid] for uid in uids]


def answers(data):
    """The text and the header of each message in a FETCH answer."""
    found = []
    for part in data:
        text, literal = part if isinstance(part, tuple) else (part or b"", None)
        if re.match(rb"\d+ \(", text):
            found.append([b"", b""])
        if not found:
            continue
        found[-1][0] += text + b" "
        found[-1][1] += literal or b""
    # Without a header it is news about a flag that nobody asked for.
    return [(text, header) for text, header in found if b"BODY[HEADER]" in text]


def received(text):
    """Seconds since 1970, or None for a date that cannot be read."""
    for form in ("%d-%b-%Y %H:%M:%S %z", "%Y-%m-%dT%H:%M:%SZ"):
        try:
            date = datetime.datetime.strptime(text.strip(), form)
        except ValueError:
            continue
        return int((date if date.tzinfo else date.replace(tzinfo=datetime.timezone.utc)).timestamp())
    return None


# ---- source


def source():
    folder = live_dir()
    connect = sign_in()
    # An old count must not pass for this one when this one fails.
    if (folder / "source.json").exists():
        os.replace(folder / "source.json", folder / "source-before.json")
    server = connect()
    began, folders = now(), []
    for path, name, holds_mail in list_folders(server, folder):
        with naming(folder, path):
            messages = read_folder(server, name) if holds_mail else []
        folders.append({"path": path, "holds_mail": holds_mail, "messages": messages})
    server.logout()
    folders.sort(key=lambda f: (source_key(f["path"]), f["path"]))
    counted = [f for f in folders if f["holds_mail"] and not is_left_out(f["path"])]
    keys = sorted({source_key(f["path"]) for f in counted})
    for f in counted:
        f["nr"] = keys.index(source_key(f["path"])) + 1
    save(folder, "source.json", {"counted": began, "folders": folders})

    def line(what, some):
        mails = [m for f in some for m in f["messages"]]
        size = sum(m[2] for m in mails) / 1e6
        print(f"{what}: folders {len(some)}, messages {len(mails)}, megabytes {size:.1f}")
        return mails

    with_mail = [f for f in folders if f["holds_mail"]]
    mails = line("source", with_mail)
    line("  of these for compare", counted)
    ids = collections.Counter(m[0] for m in mails if m[0])
    print(f"  read {sum(chr(92) + 'Seen' in m[1] for m in mails)}, without a Message-ID "
          f"{sum(not m[0] for m in mails)}, with the Message-ID of another one {sum(ids.values()) - len(ids)}")
    if (folder / "source-before.json").exists():
        against(load(folder, "source-before.json", "source")["folders"], folders)


def against(before, after):
    """Shows that a run changed nothing at the source."""
    def content(folders, part):
        return {tuple(f["path"]): collections.Counter(json.dumps(part(m)) for m in f["messages"]) for f in folders}

    (old, new), (old_flags, new_flags) = [
        [content(folders, part) for folders in (before, after)] for part in (lambda m: [m[0], m[2], m[3]], lambda m: m)
    ]
    messages = {path for path in old.keys() | new.keys() if old.get(path) != new.get(path)}
    flags = {path for path in old_flags.keys() & new_flags.keys() if old_flags[path] != new_flags[path]} - messages
    print(f"  against the count before: folders with other messages {len(messages)}, with other flags {len(flags)}")


# ---- dest


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *_):
        return None  # the token would go along to another host


class Graph:
    def __init__(self):
        tenant, client = need("LIVE_GRAPH_TENANT_ID"), need("LIVE_GRAPH_CLIENT_ID")
        secret, account = need("LIVE_GRAPH_CLIENT_SECRET"), need("LIVE_GRAPH_ACCOUNT")
        test = test_server("COUNT_TEST_GRAPH")
        self.host = test or "https://graph.microsoft.com"
        self.mailbox = f"{self.host}/v1.0/users/{urllib.parse.quote(account, safe='')}"
        self.opener = urllib.request.build_opener(NoRedirect, urllib.request.HTTPSHandler(context=tls(test)))
        self.headers = {}
        form = {"grant_type": "client_credentials", "client_id": client, "client_secret": secret,
                "scope": "https://graph.microsoft.com/.default"}
        login = test or "https://login.microsoftonline.com"
        token = self.ask(f"{login}/{urllib.parse.quote(tenant, safe='')}/oauth2/v2.0/token",
                         urllib.parse.urlencode(form).encode())
        self.headers = {"Authorization": f"Bearer {token['access_token']}"}

    def ask(self, url, body=None, may_miss=False):
        """The JSON of an answer. Every call here only reads, so it may be sent again."""
        for wait in [*WAITS, None]:
            after = None
            try:
                with self.opener.open(urllib.request.Request(url, body, self.headers), timeout=TIMEOUT) as answer:
                    found = json.loads(answer.read())
                if not isinstance(found, dict):
                    raise ValueError
                return found
            except urllib.error.HTTPError as error:
                if may_miss and error.code == 404:
                    return None
                what = f"{error.code}{graph_code(error)}"
                after = error.headers.get("Retry-After")
                if error.code not in (429, 500, 502, 503, 504):
                    raise Stop(f"Microsoft 365 answered {what}") from None
            except (OSError, http.client.HTTPException, ValueError) as error:
                # An answer that breaks off is one of these.
                if isinstance(getattr(error, "reason", None), ssl.SSLCertVerificationError):
                    raise Stop("Microsoft 365: the certificate of the server is not accepted") from None
                what = f"nothing that can be read ({type(error).__name__})"
            if wait is None:
                raise Stop(f"Microsoft 365 answered {what}, {len(WAITS) + 1} times")
            time.sleep(min(int(after), TIMEOUT) if after and after.isdigit() else wait)

    def pages(self, path):
        """Every item of every page."""
        items, seen, url = {}, set(), self.mailbox + path
        while url:
            seen.add(url)
            page = self.ask(url)
            if not isinstance(page.get("value"), list):
                raise Stop("Microsoft 365: a page has no list")
            for item in page["value"]:
                if not item.get("id") or item["id"] in items:
                    raise Stop("Microsoft 365: a listing has an item twice or without an id. "
                               "If the mailbox changed just now, start again")
                items[item["id"]] = item
            url = page.get("@odata.nextLink")
            if url:
                url = urllib.parse.quote(url, safe="%/:=&?~#+!$,;'@()*[]")
                if url in seen or not url.startswith(self.host + "/"):
                    raise Stop("Microsoft 365: the link to the next page leads nowhere")
        return list(items.values())

    def folders(self, private):
        """(path, id of the top folder above it or of itself, item) of every folder, search folders left out, and
        how many folders the parents say but do not list. The mailbox itself also counts its calendars and
        contacts, so its number is not asked for."""
        fields = "$top=100&includeHiddenFolders=true&$select=id,displayName,childFolderCount,totalItemCount,isHidden"
        open_, found, lost = [((), None, 0, "/mailFolders")], [], 0
        while open_:
            above, top, says, address = open_.pop()
            with naming(private, above):
                children = self.pages(f"{address}?{fields}")
            lost += max(0, says - len(children))
            for item in children:
                if item.get("@odata.type") == "#microsoft.graph.mailSearchFolder":
                    continue
                path = (*above, item.get("displayName") or "(unnamed)")
                if len(path) > 300:
                    raise Stop("Microsoft 365: the folders have no end")
                found.append((path, top or item["id"], item))
                address = f"/mailFolders/{urllib.parse.quote(item['id'], safe='')}/childFolders"
                open_.append((path, top or item["id"], item.get("childFolderCount") or 0, address))
        return found, lost


def graph_code(error):
    try:
        body = json.loads(error.read())["error"]
        code = body["code"] if isinstance(body, dict) else body
        return f" {code}" if re.fullmatch("[A-Za-z_]{1,60}", code) else ""
    except (OSError, http.client.HTTPException, ValueError, KeyError, TypeError):
        return ""


def dest():
    folder = live_dir()
    # An old count must not pass for this one when this one fails.
    (folder / "dest.json").unlink(missing_ok=True)
    graph, began = Graph(), now()
    # The fixed names find the standard folders in a mailbox of any language. The shown name is no proof: mail in a
    # second folder "Sent" beside Sent Items is in the wrong place.
    roles = {}
    for role in sorted(set(ROLES.values())):
        found = graph.ask(f"{graph.mailbox}/mailFolders/{role}?$select=id", may_miss=role != "inbox")
        if found:
            roles[found["id"]] = role
    listed, lost = graph.folders(folder)
    folders = []
    for path, top, item in listed:
        address = f"/mailFolders/{urllib.parse.quote(item['id'], safe='')}/messages"
        fields = "$top=1000&$select=id,internetMessageId,subject,receivedDateTime,isRead,hasAttachments"
        with naming(folder, path):
            found = graph.pages(f"{address}?{fields}")
        messages = [
            [fingerprint(m.get("internetMessageId")), bool(m.get("isRead")), bool(m.get("hasAttachments")),
             received(m.get("receivedDateTime") or ""), shown(m.get("internetMessageId"), m.get("subject"))]
            for m in found
        ]
        folders.append({"path": path, "role": roles.get(top),
                        "hidden": bool(item.get("isHidden")), "says": item.get("totalItemCount") or 0,
                        "messages": messages})
    save(folder, "dest.json", {"counted": began, "folders": folders, "folders_not_listed": lost})
    mails = [m for f in folders for m in f["messages"]]
    print(f"destination: folders {len(folders)}, messages {len(mails)}")
    print(f"  read {sum(m[1] for m in mails)}, with attachments {sum(m[2] for m in mails)}, "
          f"without a Message-ID {sum(not m[0] for m in mails)}")
    left = {role: sum(len(f["messages"]) for f in folders if f["role"] == role and len(f["path"]) == 1)
            for role in ("drafts", "deleteditems")}
    print(f"  left over: in Drafts {left['drafts']}, in Deleted Items {left['deleteditems']}")


# ---- compare


Message = collections.namedtuple("Message", "id received read shown")


def same_date(one, other):
    return None not in (one.received, other.received) and abs(one.received - other.received) <= 1


def match(mine, there):
    """What one side has and the other has not, which messages belong together, and how many of these have an id only
    at the destination."""
    ours, theirs = collections.defaultdict(list), collections.defaultdict(list)
    for side, messages in ((ours, mine), (theirs, there)):
        for m in sorted(messages, key=lambda m: (m.received or 0, m.read)):
            side[m.id].append(m)
    missing, extra, partners, named = [], [], [], 0
    for one in ours.keys() | theirs.keys():
        a, b = ours.get(one, []), theirs.get(one, [])
        # The date says which of several copies belong together, and which of the messages without an id.
        for m in a[:]:
            other = next((n for n in b if same_date(m, n)), None)
            if other:
                a.remove(m)
                b.remove(other)
                partners.append((m, other))
        partners += zip(a, b)
        both = min(len(a), len(b))
        missing += a[both:]
        extra += b[both:]
    # A server may give an id to a message that has none.
    for m in [m for m in missing if m.id is None]:
        other = next((n for n in extra if n.id and n.id not in ours and same_date(m, n)), None)
        if other:
            missing.remove(m)
            extra.remove(other)
            partners.append((m, other))
            named += 1
    return missing, extra, partners, named


def entry(m):
    when = m.received is not None and datetime.datetime.fromtimestamp(m.received, datetime.timezone.utc)
    return {"messageId": m.shown, "date": when.strftime("%Y-%m-%dT%H:%M:%SZ") if when else None, "sha256": m.id}


def compare():
    folder = live_dir()
    left, right = load(folder, "source.json", "source"), load(folder, "dest.json", "dest")
    print(f"source counted {left['counted']}, destination counted {right['counted']}")
    if right["counted"] < left["counted"]:
        raise Stop("dest.json is older than source.json: run count.py dest, then compare again")
    pairs, apart = collections.defaultdict(lambda: ([], [])), [0, 0]
    for side, folders in enumerate((left["folders"], right["folders"])):
        for f in folders:
            if is_left_out(f["path"]):
                apart[side] += len(f["messages"])
            elif side or f["holds_mail"]:
                key = key_of(f["path"], f["role"]) if side else source_key(f["path"])
                pairs[key][side].append(f)
    # First the numbers that `source` gave, then what only the destination has.
    order = sorted(pairs, key=lambda key: (not pairs[key][0], key))
    totals, rows, empty = collections.Counter(), [], 0
    known = {m[0] for f in left["folders"] for m in f["messages"]} - {None}
    for key in order:
        ours, theirs = pairs[key]
        mine = [Message(m[0], m[3], "\\Seen" in m[1], m[4]) for f in ours for m in f["messages"]]
        there = [Message(m[0], m[3], m[1], m[4]) for f in theirs for m in f["messages"]]
        # A folder that holds more than its list shows. In a hidden one that is no mail.
        doubt = sum(f["says"] > len(f["messages"]) for f in theirs if ours or not f["hidden"])
        if not ours and not there and not doubt:
            empty += 1
            continue
        missing, extra, partners, named = match(mine, there)
        read = [m for m, other in partners if m.read != other.read]
        date = [m for m, other in partners if not same_date(m, other)]
        numbers = {"source": len(mine), "destination": len(there), "missing": len(missing), "extra": len(extra)}
        totals.update(numbers)
        totals.update({"alone": not (ours and theirs), "doubt": doubt, "read": len(read), "date": len(date),
                       "named": named})
        # A kill between the import of a message and the note of its id leaves the draft: one, of a message we know.
        if extra and extra[0].id in known and all(f["role"] == "drafts" and len(f["path"]) == 1 for f in theirs):
            totals.update({"draft": 1, "draft_alone": not ours})
        note = "" if ours and theirs else f", no folder at the {'destination' if ours else 'source'}"
        note += ", the folder holds more than its list shows" if doubt else ""
        nr = ours[0]["nr"] if ours else len(rows) + 1
        print(f"folder-{nr:02} " + ", ".join(f"{name} {n}" for name, n in numbers.items()) + note)
        rows.append({"nr": nr, "names": [[f["path"] for f in side] for side in (ours, theirs)], "numbers": numbers,
                     **{what: [entry(m) for m in some] for what, some in (
                         ("missing", missing), ("extra", extra), ("other_read_mark", read), ("other_date", date))}})
    save(folder, "compare.json", rows)
    if not totals["source"]:
        raise Stop("the source has no message, so there is nothing to compare")
    lost = right["folders_not_listed"]
    print("all       " + ", ".join(f"{name} {totals[name]}" for name in ("source", "destination", "missing", "extra")))
    print(f"folders without a partner {totals['alone']}, folders that hold more than their list shows "
          f"{totals['doubt']}, folders that were not listed {lost}")
    print(f"empty folders only at the destination {empty}, left out: folder {LEFT_OUT}, source {apart[0]}, "
          f"destination {apart[1]}")
    print(f"messages without a Message-ID that got one at the destination {totals['named']}")
    print(f"other read mark {totals['read']}, other received date {totals['date']}")
    if (totals["missing"] or totals["extra"] > totals["draft"] or totals["alone"] > totals["draft_alone"]
            or totals["doubt"] or lost):
        print("RESULT: NOT the same. compare.json in LIVE_DIR names the folders and the messages")
        return 1
    if totals["read"] or totals["date"]:
        print(f"RESULT: every message is there, but read marks differ for {totals['read']} and received dates for "
              f"{totals['date']}. compare.json in LIVE_DIR names them")
        return 1
    print("RESULT: the same, apart from 1 draft that the kill of step 6 left in Drafts" if totals["draft"] else
          "RESULT: the same on both sides")
    return 0


# ---- make


def text_part(text, kind="plain"):
    return f"Content-Type: text/{kind}; charset=utf-8\r\nContent-Transfer-Encoding: base64\r\n\r\n" + lines(text.encode())


def file_part(kind, name, data, more="Content-Disposition: attachment"):
    return (f'Content-Type: {kind}; name="{name}"\r\n{more}; filename="{name}"\r\n'
            f"Content-Transfer-Encoding: base64\r\n\r\n{lines(data)}")


def lines(data):
    return base64.encodebytes(data).decode().replace("\n", "\r\n")


def multipart(kind, *parts):
    mark = f"part-{hashlib.sha256(''.join(parts).encode()).hexdigest()[:16]}"
    body = "".join(f"--{mark}\r\n{part}\r\n" for part in parts)
    return f'Content-Type: multipart/{kind}; boundary="{mark}"\r\n\r\n{body}--{mark}--\r\n'


PIXEL = base64.b64decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==")


def specials():
    """The three messages that a person opens on both sides."""
    signature = file_part("application/pkcs7-signature", "smime.p7s", b"made-up signature, signs nothing")
    signed = multipart('signed; protocol="application/pkcs7-signature"; micalg=sha-256',
                       text_part("This message has a made-up signature."), signature)
    inner = ("From: Inner Sender <inner@example.com>\r\nTo: Test Person <test.person@example.com>\r\n"
             "Subject: the message inside\r\nDate: Wed, 31 Jan 2024 22:00:00 +0000\r\n"
             "Message-ID: <inside@count.example.com>\r\nMIME-Version: 1.0\r\n" + text_part("I was forwarded."))
    forwarded = multipart("mixed", text_part("See the message inside."),
                          f"Content-Type: message/rfc822\r\nContent-Disposition: attachment\r\n\r\n{inner}")
    picture = file_part("image/png", "dot.png", PIXEL, "Content-ID: <dot@example.com>\r\nContent-Disposition: inline")
    page = text_part('<p>One dot: <img src="cid:dot@example.com" width="40" height="40"></p>', "html")
    return [("signed", signed), ("forwarded", forwarded), ("inline picture", multipart("related", page, picture))]


def set_id(name, n):
    return f"<{name}-{n:04}@count.example.com>"


def invented(name):
    """(folder, flags, received date, bytes) of each message of a set. The same bytes at every start."""
    rows = SETS[name]
    total, files = sum(row[1] for row in rows), sum(row[2] for row in rows)
    first = datetime.datetime(2015, 1, 5, 7, 30, tzinfo=datetime.timezone.utc)
    last = datetime.datetime(2026, 11, 30, 19, 45, tzinfo=datetime.timezone.utc)
    n = file = 0
    left = specials() if name == "main" else []
    for folder, count, with_file, smallest, largest in rows:
        for at in range(count):
            n += 1
            zone = datetime.timezone(datetime.timedelta(minutes=(0, 60, 180, 330, -300, -480)[n % 6]))
            date = (first + (last - first) * (n / total)).replace(microsecond=0).astimezone(zone)
            text = f"Invented message {n} of the set {name}. Viele Grüße, nothing here is real.\r\n" * (1 + n % 7)
            subject, body = f"{name} {n:04}", text_part(text)
            if n % 4 == 1:
                page = text_part(f"<html><body><h1>{subject}</h1><p>{text}</p></body></html>", "html")
                body = multipart("alternative", body, page)
            # The messages with a file are spread over the folder, and the sizes over the folders.
            if at * with_file // count != (at + 1) * with_file // count:
                step = (file * 67 % files) / max(1, files - 1)
                # Most are small, as in real mail: the exponent keeps the whole set near 150 MB.
                size = round(smallest * (largest / smallest) ** step ** 4)
                data = hashlib.shake_256(f"{name} {n}".encode()).digest(size)
                body = multipart("mixed", body, file_part("application/octet-stream", f"file-{n:04}.bin", data))
                subject += f" file of {size} bytes"
                file += 1
            elif left:
                kind, body = left.pop(0)
                subject += f" {kind}"
            if n % 10 == 0:
                subject = f"=?utf-8?B?{base64.b64encode((subject + ' für Jürgen').encode()).decode()}?="
            sent = email.utils.format_datetime(date - datetime.timedelta(hours=5))
            head = (f"From: Test Sender <sender@example.com>\r\nTo: Test Person <test.person@example.com>\r\n"
                    f"Subject: {subject}\r\nDate: {sent}\r\nMessage-ID: {set_id(name, n)}\r\n"
                    "MIME-Version: 1.0\r\n")
            flags = " ".join(flag for flag, every in (("\\Seen", n % 3), ("\\Flagged", n % 17 == 0),
                                                      ("\\Answered", n % 11 == 0)) if every)
            yield folder, flags, imaplib.Time2Internaldate(date), (head + body).encode()


def make(names):
    private, connect = live_dir(), sign_in()
    server = connect()
    there = {tuple(path): (name, holds_mail) for path, name, holds_mail in list_folders(server, private)}
    inbox = next((path for path in there if len(path) == 1 and path[0].lower() == "inbox"), ("INBOX",))
    root = ask(server, "the folder list", server.list, '""', '""')[0] or b""
    separator = re.match(rb'\([^)]*\) "(\\?.)"', root[0] if isinstance(root, tuple) else root)
    separator = separator[1][-1:].decode() if separator else "/"

    # The ids of each set in each folder, in the order of `invented`.
    wanted = {}
    for name in names:
        n = 0
        for path, count, *_ in SETS[name]:
            wanted[name, path] = [fingerprint(set_id(name, at)) for at in range(n + 1, n + count + 1)]
            n += count
    wires, new, had, others = {}, [], set(), [0, 0]
    for path in dict.fromkeys(path for _, path in wanted):
        if any(separator in part for part in path):
            raise Stop("IMAP: this server splits a folder name of the set. Nothing was changed")
        path_there = inbox if path == ("INBOX",) else path
        wires[path], holds_mail = there.get(path_there, (to_utf7(separator.join(path_there)), None))
        if holds_mail is None:
            new.append(path)
            continue
        with naming(private, path):
            if not holds_mail:
                raise Stop("IMAP: a folder of the set is there and cannot hold mail. Nothing was changed")
            found = collections.Counter(m[0] for m in read_folder(server, wires[path]))
            ours = {one for (_, its), ids in wanted.items() if its == path for one in ids if found[one]}
            if any(found[one] > 1 for one in ours):
                raise Stop("a folder holds a message of the set twice. Nothing was changed. Delete the folder, or in "
                           "the Inbox the messages of the set, then start again")
        had |= ours
        others[path != ("INBOX",)] += sum(found.values()) - len(ours)
    print(f"before the first message: {len(had)} of {sum(map(len, wanted.values()))} of the set are there. Other "
          f"messages in the Inbox {others[0]}, in the other folders of the set {others[1]}", flush=True)
    for path in new:
        if path != ("INBOX",):
            ask(server, "making a folder", server.create, quoted(wires[path]))

    def again(act):
        """`act`, and once more after a wait when the server refuses or the connection ends."""
        nonlocal server
        for wait in [*WAITS, None]:
            try:
                server = server or connect()
                return act()
            except Stop as error:
                if not isinstance(error, Refused):
                    server = None
                if "[TOOBIG]" in str(error):
                    raise
                if wait is None:
                    error.args = (f"{error}, {len(WAITS) + 1} times",)
                    raise
            time.sleep(wait)

    def ids_in(path):
        return collections.Counter(m[0] for m in read_folder(server, wires[path]))

    def put(path, one, *message):
        unsure = False

        def act():
            nonlocal unsure
            # The message may have landed before the connection ended.
            if unsure and ids_in(path)[one]:
                return
            unsure = True
            try:
                ask(server, "APPEND", server.append, quoted(wires[path]), *message)
            except Refused:
                unsure = False
                raise

        again(act)

    for name in names:
        done, size, refused, began = 0, 0, set(), time.monotonic()
        ids = [one for path, *_ in SETS[name] for one in wanted[name, path]]
        for one, (path, flags, date, mime) in zip(ids, invented(name)):
            if one in had:
                continue
            try:
                put(path, one, f"({flags})", date, mime)
            except Stop as error:
                if name != LEFT_OUT:
                    with naming(private, path):
                        raise Stop(f"{error}. {done} messages of {name} were put. Start make again: it goes on from "
                                   "here") from None
                print(f"{name}: not accepted. {error}")
                refused.add(one)
                continue
            done += 1
            size += len(mime)
            if done % 100 == 0:
                print(f"{name}: {done} messages", flush=True)
        for path, *_ in SETS[name]:
            with naming(private, path):
                found = again(lambda: ids_in(path))  # noqa: B023
                if any(found[one] != 1 for one in wanted[name, path] if one not in refused):
                    raise Stop(f"{name}: a folder does not hold every message of the set once. Start make again")
        print(f"{name}: put {done} messages, {size / 1e6:.1f} megabytes into {len(SETS[name])} folders in "
              f"{(time.monotonic() - began) / 60:.1f} minutes, {len(had & set(ids))} were there before")
    if server:
        server.logout()


# ----


# ---- look


def look():
    """Writes 20 messages as `make` made them: one of each folder, the special ones, the largest, and some by chance."""
    folder = live_dir()
    mails = [(path, flags, received(date.strip('"')), email.message_from_bytes(mime, policy=email.policy.default),
              len(mime)) for path, flags, date, mime in invented("main")]
    kinds = [kind for kind, _ in specials()]
    # The same choice at every start, so that a person can go on later.
    order = random.Random("look").sample(range(len(mails)), len(mails))
    of_folder = {}
    for n in order:
        of_folder.setdefault(mails[n][0], n)
    chosen = [n for n in order if any(kind in mails[n][3]["Subject"] for kind in kinds)] + list(of_folder.values())
    chosen.append(max(order, key=lambda n: mails[n][4]))
    chosen += [n for n in order if "file of" in mails[n][3]["Subject"] and n not in chosen][:2] + order
    chosen = sorted(list(dict.fromkeys(chosen))[:20])
    write(folder, "look.html", LOOK.format("".join(look_row(at, *mails[n][:4]) for at, n in enumerate(chosen, 1))))
    print(f"look: {len(chosen)} messages. Open look.html in LIVE_DIR")


LOOK = """<!doctype html><meta charset="utf-8"><title>Old side</title>
<style>body{{font:15px sans-serif;margin:2em}}table{{border-collapse:collapse}}
td,th{{border:1px solid #999;padding:.5em;vertical-align:top;text-align:left}}</style>
<h1>Old side: the messages as they were put in</h1>
<table><tr><th>No.<th>Folder<th>Subject<th>Received<th>Mark<th>Text and files</tr>{}</table>
"""


def look_row(at, path, flags, date, mail):
    texts, files = {}, []
    for part in mail.walk():
        if part.get_content_type() == "message/rfc822":
            files.append(f"<b>message inside: {html.escape(part.get_content()['Subject'])}</b>")
        elif part.get_filename():
            data = part.get_payload(decode=True)
            files.append(f"<b>{html.escape(part.get_filename())}</b>, {len(data):,} bytes, "
                         f"{hashlib.sha256(data).hexdigest()}")
            if part["Content-ID"]:
                picture = f"data:{part.get_content_type()};base64,{base64.b64encode(data).decode()}"
                name = "cid:" + part["Content-ID"].strip("<>")
                texts = {kind: text.replace(name, picture) for kind, text in texts.items()}
        elif not part.is_multipart():
            texts.setdefault(part.get_content_type(), part.get_content())
    text = texts.get("text/html") or f"<pre>{html.escape(texts['text/plain'])}</pre>"
    when = datetime.datetime.fromtimestamp(date).astimezone().strftime("%Y-%m-%d %H:%M %z")
    cells = [str(at), html.escape(" / ".join(path)), html.escape(mail["Subject"]), when,
             ("read" if "\\Seen" in flags else "not read") + (", flag" if "\\Flagged" in flags else "")]
    return "<tr>" + "".join(f"<td>{cell}</td>" for cell in cells) + f"<td>{text}{'<br>'.join(files)}</td></tr>\n"


def main(args):
    if args == ["look"]:
        return look()
    if args == ["source"]:
        return source()
    if args == ["dest"]:
        return dest()
    if args == ["compare"]:
        return compare()
    if args[:1] == ["make"]:
        if "--test-mailbox" not in args:
            raise Stop("make writes into the old mailbox. Never point it at a mailbox a person uses. "
                       "If it is a test mailbox: count.py make --test-mailbox", 2)
        rest = [arg for arg in args[1:] if arg != "--test-mailbox"]
        if not rest:
            return make(DEFAULT_SETS)
        if len(rest) == 2 and rest[0] == "--set" and rest[1] in SETS:
            return make(rest[1:])
    raise Stop(f"usage: count.py make --test-mailbox [--set {'|'.join(SETS)}] | source | dest | compare | look", 2)


def guarded(args):
    """The exit code. The text of a foreign error can hold an address, so only its kind and place are shown."""
    try:
        return main(args) or 0
    except Stop as stop:
        print(f"count.py: {stop}", file=sys.stderr)
        return stop.code
    except KeyboardInterrupt:
        print("count.py: stopped by hand, no result", file=sys.stderr)
        return 130
    except Exception as error:  # noqa: BLE001
        at = error.__traceback__
        while at.tb_next and at.tb_next.tb_frame.f_code.co_filename == __file__:
            at = at.tb_next
        print(f"count.py: stopped by {type(error).__name__} at line {at.tb_lineno}, no result", file=sys.stderr)
        return 3


if __name__ == "__main__":
    sys.exit(guarded(sys.argv[1:]))
