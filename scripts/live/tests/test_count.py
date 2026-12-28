"""Tests of count.py against two servers on this computer: python3 scripts/live/tests/test_count.py

Every test starts from a mailbox that arrived complete, breaks one thing and wants to see it. Needs `openssl`.
"""
import base64
import collections
import contextlib
import copy
import email.message
import hashlib
import http.server
import io
import itertools
import json
import os
import pathlib
import re
import shutil
import socketserver
import ssl
import stat
import subprocess
import sys
import tempfile
import threading
import unittest
import urllib.parse
from unittest import mock

sys.dont_write_bytecode = True
sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[1]))
import count  # noqa: E402

COUNT = pathlib.Path(count.__file__)
OLD, NEW, PASSWORD, SECRET = "box@old.example.com", "box@new.example.com", "imap-hunter2-ü", "graph~hunter2&1="
TENANT, CLIENT = "11111111-2222-3333-4444-555555555555", "66666666-7777-8888-9999-000000000000"
DATE = "05-Jan-2026 10:00:00 +0300"
STANDARD = {"inbox": "Inbox", "sentitems": "Sent Items", "drafts": "Drafts", "deleteditems": "Deleted Items",
            "junkemail": "Junk Email"}

Mail = collections.namedtuple("Mail", "mime flags date")


def mail(message_id, flags="\\Seen", date=DATE, body="text"):
    head = f"Message-ID: {message_id}\r\n" if message_id else ""
    return Mail(f"From: a@example.com\r\n{head}Subject: hunter2\r\n\r\n{body}\r\n".encode(), flags, date)


def mails(name, number):
    return [mail(f"<{name}{n}@example.com>") for n in range(1, number + 1)]


class Imap(socketserver.ThreadingTCPServer):
    allow_reuse_address = daemon_threads = True

    def __init__(self, context):
        super().__init__(("127.0.0.1", 0), ImapSession)
        self.context, self.log, self.faults, self.away, self.separator = context, [], {}, 0, "/"
        self.folders = {}  # name on the wire: [attributes, mails]

    def add(self, path, some=(), attributes=""):
        self.folders[count.to_utf7("/".join(path)).decode()] = [attributes, list(some)]

    def handle_error(self, *_):
        pass  # a client that left


class ImapSession(socketserver.StreamRequestHandler):
    def setup(self):
        self.request = self.server.context.wrap_socket(self.request, server_side=True)
        super().setup()

    def finish(self):
        super().finish()
        self.request.close()

    def say(self, text):
        self.wfile.write(text if isinstance(text, bytes) else text.encode() + b"\r\n")

    def handle(self):
        server, folder = self.server, None
        if server.away:
            server.away -= 1
            return
        self.say("* OK [CAPABILITY IMAP4rev1 AUTH=PLAIN] ready")
        while True:
            line = self.rfile.readline().decode().rstrip("\r\n")
            if not line:
                return
            tag, line = line.split(" ", 1)
            words = [w[1:-1] if w[0] == '"' else w for w in re.findall(r'"[^"]*"|\([^)]*\)|\S+', line)]
            name = " ".join(words[:2] if words[0] == "UID" else words[:1])
            server.log.append(line)
            faults = server.faults.get(name)
            fault = faults.pop(0) if faults else None
            if name == "APPEND":
                self.say("+ go")
                mime = self.rfile.read(int(words[-1][1:-1]))
                self.rfile.readline()
                if fault == "drop, and other mail comes in":
                    server.folders[words[1]][1].append(mail("<news@example.com>"))
                    return
            if fault == "drop":
                return
            if fault and fault.startswith(("NO", "BAD")):
                self.say(f"{tag} {fault}")
                continue
            if name == "AUTHENTICATE":
                self.say("+ ")
                good = base64.b64decode(self.rfile.readline()).decode() == f"\0{OLD}\0{PASSWORD}"
                self.say(f"{tag} OK in" if good else f"{tag} NO [AUTHENTICATIONFAILED] {OLD} hunter2")
                continue
            if name == "LIST":
                if words[2] == "":
                    self.say(f'* LIST (\\Noselect) "{server.separator}" ""')
                for wire, (attributes, _) in server.folders.items() if words[2] == "*" else ():
                    if fault == "literal":
                        self.say(f'* LIST ({attributes}) "{server.separator}" {{{len(wire)}}}')
                        self.say(wire)
                    else:
                        self.say(f'* LIST ({attributes}) "{server.separator}" "{wire}"')
            elif name == "EXAMINE":
                folder = server.folders[words[1]][1]
                self.say(f"* {len(folder)} EXISTS")
            elif name == "UID SEARCH":
                uids = [str(101 + n) for n in range(len(folder))]
                self.say("* SEARCH " + " ".join(uids[:-1] if fault == "short" else uids))
            elif name == "UID FETCH":
                wanted = words[2].split(",")
                for n, m in enumerate(folder):
                    if str(101 + n) not in wanted or fault == "short" and str(101 + n) == wanted[-1]:
                        continue
                    head = m.mime.split(b"\r\n\r\n")[0] + b"\r\n\r\n"
                    date = "" if fault == "no date" else f'INTERNALDATE "{m.date}" '
                    self.say(f"* {n + 1} FETCH (UID {101 + n} {date}RFC822.SIZE {len(m.mime)} "
                             f"BODY[HEADER] {{{len(head)}}}")
                    self.say(head + f" FLAGS ({m.flags} \\Recent))\r\n".encode())
                    self.say(f"* {n + 1} FETCH (FLAGS ({m.flags}))")  # news that nobody asked for
            elif name == "CREATE":
                server.folders[words[1]] = ["", []]
            elif name == "APPEND":
                server.folders[words[1]][1].append(Mail(mime, words[2][1:-1], words[3]))
                if fault == "land and drop":
                    return
            elif name == "LOGOUT":
                self.say("* BYE")
            elif name != "CAPABILITY":
                self.say(f"{tag} BAD {name}")  # SELECT and STORE too: the source is never opened for writing
                continue
            else:
                self.say("* CAPABILITY IMAP4rev1 AUTH=PLAIN")
            self.say(f"{tag} OK done")


class Folder:
    def __init__(self, path, some=(), **more):
        self.path, self.mails, self.more = tuple(path), list(some), more


class Graph(http.server.ThreadingHTTPServer):
    page = 3

    def __init__(self, context):
        super().__init__(("127.0.0.1", 0), GraphCall)
        self.socket = context.wrap_socket(self.socket, server_side=True)
        self.url = f"https://localhost:{self.server_address[1]}"
        self.folders, self.log = [Folder([name]) for name in STANDARD.values()], []
        self.fault = lambda path, skip: None

    def at(self, *path):
        found = [f for f in self.folders if f.path == path]
        if not found:
            found = [Folder(path)]
            self.folders += found
        return found[0]

    attached = ()

    def children(self, path):
        return [f for f in self.folders if f.path[:-1] == path]


class GraphCall(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def reply(self, status, body, cut=False, **headers):
        data = json.dumps(body).encode()
        self.send_response(status)
        for name, value in {"Content-Length": len(data), **headers}.items():
            self.send_header(name.replace("_", "-"), str(value))
        self.end_headers()
        self.wfile.write(data[:len(data) // 2] if cut else data)

    def do_POST(self):
        form = dict(urllib.parse.parse_qsl(self.rfile.read(int(self.headers["Content-Length"])).decode()))
        good = self.path == f"/{TENANT}/oauth2/v2.0/token" and form == {
            "grant_type": "client_credentials", "client_id": CLIENT, "client_secret": SECRET,
            "scope": "https://graph.microsoft.com/.default"}
        text = f"{NEW} hunter2"
        self.reply(200, {"access_token": "tok"}) if good else self.reply(
            401, {"error": "invalid_client", "error_description": text})

    def do_GET(self):
        server, url = self.server, urllib.parse.urlsplit(self.path)
        query = dict(urllib.parse.parse_qsl(url.query))
        path, skip = urllib.parse.unquote(url.path), int(query.get("$skip", 0))
        server.log.append(path)
        start = f"/v1.0/users/{NEW}/mailFolders"
        assert self.headers["Authorization"] == "Bearer tok" and path.startswith(start)
        fault = server.fault(path[len(start):], skip)
        if isinstance(fault, int):
            headers = {"Location": "https://localhost:1/"} if fault == 302 else {"Retry_After": 0}
            return self.reply(fault, {"error": {"code": "SomeCode", "message": f"{NEW} hunter2"}}, **headers)
        parts = [p for p in path[len(start):].split("/") if p]
        ids = {f"id-{n}=": f for n, f in enumerate(server.folders)}
        names = {f: i for i, f in ids.items()}
        if len(parts) == 1:
            folder = server.at(STANDARD[parts[0]])
            return self.reply(200, {"id": names[folder]})
        if parts and parts[1] == "messages":
            items = []
            for n, m in enumerate(ids[parts[0]].mails):
                found = re.search(rb"^Message-ID: (.*)\r$", m.mime, re.M)
                item = {"id": f"m{n}", "isRead": "\\Seen" in m.flags,
                        "hasAttachments": any(one.encode() in m.mime for one in server.attached),
                        "receivedDateTime": count.datetime.datetime.fromtimestamp(
                            count.received(m.date or DATE), count.datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")}
                if not m.date:
                    del item["receivedDateTime"]
                if found:
                    item["internetMessageId"] = found[1].decode()
                items.append(item)
        else:
            assert query["includeHiddenFolders"] == "true"
            above = ids[parts[0]].path if parts else ()
            items = [{"id": names[f], "displayName": f.path[-1], "childFolderCount": len(server.children(f.path)),
                      "totalItemCount": len(f.mails), **f.more} for f in server.children(above)]
        body, end = {"value": items[skip:skip + server.page]}, skip + server.page
        if fault == "the same link again":
            body["@odata.nextLink"], body["value"] = server.url + self.path, []
        elif end < len(items) and fault != "last page lost":
            host = "https://localhost:1" if fault == "other host" else server.url
            body["@odata.nextLink"] = f"{host}{url.path}?{urllib.parse.urlencode({**query, '$skip': end})}"
        self.reply(200, body, cut=fault == "cut")


class Case(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tls = pathlib.Path(tempfile.mkdtemp())
        cls.addClassCleanup(shutil.rmtree, cls.tls)
        settings = cls.tls / "openssl.cnf"
        settings.write_text("[req]\ndistinguished_name=d\nx509_extensions=x\nprompt=no\n[d]\nCN=localhost\n[x]\n"
                            "subjectAltName=DNS:localhost\nbasicConstraints=critical,CA:TRUE\n"
                            "keyUsage=critical,digitalSignature,keyCertSign\nsubjectKeyIdentifier=hash\n")
        subprocess.run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "2", "-config", settings,
                        "-keyout", cls.tls / "key.pem", "-out", cls.tls / "ca.pem"], check=True, capture_output=True)

    def setUp(self):
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        context.load_cert_chain(self.tls / "ca.pem", self.tls / "key.pem")
        self.imap, self.graph = Imap(context), Graph(context)
        for server in (self.imap, self.graph):
            threading.Thread(target=server.serve_forever, args=(0.01,), daemon=True).start()
            self.addCleanup(server.server_close)
            self.addCleanup(server.shutdown)
        self.dir = pathlib.Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.dir)
        self.env = {
            "LIVE_DIR": str(self.dir), "LIVE_WORKMAIL_REGION": "eu-west-1", "LIVE_WORKMAIL_ACCOUNT": OLD,
            "LIVE_WORKMAIL_PASSWORD": PASSWORD, "LIVE_GRAPH_TENANT_ID": TENANT, "LIVE_GRAPH_CLIENT_ID": CLIENT,
            "LIVE_GRAPH_CLIENT_SECRET": SECRET, "LIVE_GRAPH_ACCOUNT": NEW, "no_proxy": "*",
            "COUNT_TEST_IMAP": f"localhost:{self.imap.server_address[1]}", "COUNT_TEST_GRAPH": self.graph.url,
            "COUNT_TEST_CA": str(self.tls / "ca.pem")}
        for patch in (mock.patch.dict(os.environ, self.env, clear=False), mock.patch.object(count, "WAITS", [0, 0]),
                      mock.patch.object(count, "CHUNK", 3)):
            patch.start()
            self.addCleanup(patch.stop)

    def run_count(self, *args, code=0):
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            got = count.guarded(list(args))
        shown = out.getvalue() + err.getvalue()
        self.assertEqual(got, code, shown)
        names = {name for f in self.graph.folders for name in f.path} - {"Inbox", *STANDARD.values(), "large"}
        for private in ("hunter2", "example.com", TENANT, CLIENT, "id-", str(self.dir), "Traceback", *names):
            self.assertNotIn(private, shown)
        return shown

    def stopped(self):
        """The folders that the last command named before it stopped."""
        return json.loads((self.dir / "stopped.json").read_text(encoding="utf-8"))["folders"]


class Compare(Case):
    """Numbers: 01 is the Inbox, 02 Sent Items, 03 Grüße, 04 Projekte (no mail), 05 2024 below it, 06 without ids."""

    def setUp(self):
        super().setUp()
        for path, target, some in (
            (["INBOX"], ["Inbox"], mails("i", 8)),
            (["Sent"], ["Sent Items"], mails("s", 4)),
            (["Grüße"], ["Grüße"], mails("g", 2)),
            (["Projekte"], ["Projekte"], []),
            (["Projekte", "2024"], ["Projekte", "2024"], mails("p", 7)),
            (["Zettel"], ["Zettel"], [mail(None), mail(None), mail("<twice@example.com>"), mail("<twice@example.com>")]),
        ):
            self.imap.add(path, some)
            self.graph.at(*target).mails += some
        self.imap.add(["large"], mails("large", 1))
        self.imap.add(["Shared"], attributes="\\Noselect")

    def compare(self, code, *lines, result="RESULT: NOT the same"):
        self.run_count("source")
        self.run_count("dest")
        shown = self.run_count("compare", code=code)
        for line in lines:
            self.assertIn(line + "\n", shown)
        self.assertIn("RESULT: the same" if code == 0 else result, shown.splitlines()[-1])
        # Every other folder is right: exactly what was broken is shown.
        wrong = [line for line in shown.splitlines()
                 if line.startswith("folder-") and not re.search(r"missing 0, extra 0$", line)]
        self.assertEqual(sorted(wrong), sorted(line for line in lines if line.startswith("folder-")))
        return shown

    def test_a_complete_mailbox_is_the_same(self):
        shown = self.compare(0, "all       source 25, destination 25, missing 0, extra 0")
        self.assertIn("folders without a partner 0", shown)
        self.assertIn("left out: folder large, source 1, destination 0", shown)
        self.assertIn("got one at the destination 0\nother read mark 0, other received date 0\n", shown)
        self.assertIn("empty folders only at the destination 3", shown)
        self.assertIn("folder-06 source 4, destination 4, missing 0, extra 0", shown)
        # Only reading commands went to the source.
        words = {line.split()[0] for line in self.imap.log}
        self.assertEqual(words - {"CAPABILITY", "AUTHENTICATE", "LIST", "EXAMINE", "UID", "LOGOUT"}, set())
        self.assertFalse([line for line in self.imap.log if "BODY[" in line])

    def test_an_empty_destination_misses_everything(self):
        self.graph.folders = [Folder([name]) for name in STANDARD.values()]
        self.compare(1, "all       source 25, destination 0, missing 25, extra 0",
                     "folder-01 source 8, destination 0, missing 8, extra 0",
                     "folder-02 source 4, destination 0, missing 4, extra 0",
                     "folder-03 source 2, destination 0, missing 2, extra 0, no folder at the destination",
                     "folder-04 source 0, destination 0, missing 0, extra 0, no folder at the destination",
                     "folder-05 source 7, destination 0, missing 7, extra 0, no folder at the destination",
                     "folder-06 source 4, destination 0, missing 4, extra 0, no folder at the destination")

    def test_a_message_missing(self):
        del self.graph.at("Projekte", "2024").mails[3]
        self.compare(1, "folder-05 source 7, destination 6, missing 1, extra 0")

    def test_a_message_twice(self):
        self.graph.at("Inbox").mails += mails("i", 1)
        self.compare(1, "folder-01 source 8, destination 9, missing 0, extra 1")

    def test_one_missing_and_one_twice_do_not_cancel_out(self):
        self.graph.at("Inbox").mails[5] = self.graph.at("Inbox").mails[0]
        self.compare(1, "folder-01 source 8, destination 8, missing 1, extra 1",
                     "all       source 25, destination 25, missing 1, extra 1")

    def test_a_message_in_the_wrong_folder(self):
        self.graph.at("Grüße").mails.append(self.graph.at("Inbox").mails.pop())
        self.compare(1, "folder-01 source 8, destination 7, missing 1, extra 0",
                     "folder-03 source 2, destination 3, missing 0, extra 1")

    def test_an_extra_message(self):
        self.graph.at("Drafts").mails += mails("other", 1)
        self.compare(1, "folder-07 source 0, destination 1, missing 0, extra 1, no folder at the source")
        self.assertIn("in Drafts 1, in Deleted Items 0", self.run_count("dest"))

    DRAFT = "RESULT: the same, apart from 1 draft that the kill of step 6 left in Drafts"

    def test_the_one_draft_of_the_kill_is_good(self):
        self.graph.at("Drafts").mails += mails("i", 1)
        shown = self.compare(0, "folder-07 source 0, destination 1, missing 0, extra 1, no folder at the source")
        self.assertEqual(shown.splitlines()[-1], self.DRAFT)
        # Also when the old mailbox has a folder for drafts.
        self.imap.add(["Drafts"])
        self.assertIn(self.DRAFT, self.compare(0, "folder-01 source 0, destination 1, missing 0, extra 1"))
        self.imap.add(["Leer"])
        self.assertIn("RESULT: NOT the same", self.run_all(1))

    def test_drafts_is_the_standard_folder_and_not_a_name(self):
        with mock.patch.dict(STANDARD, drafts="Entwürfe"):
            self.graph.folders.remove(self.graph.at("Drafts"))
            self.graph.at("Entwürfe").mails += mails("i", 1)
            self.assertIn(self.DRAFT, self.run_all())
            # A word for drafts in another language, but only a folder of the person.
            self.graph.at("Brouillons").mails.append(self.graph.at("Entwürfe").mails.pop())
            self.assertIn("RESULT: NOT the same", self.run_all(1))

    def test_a_draft_beside_any_other_fault_is_red(self):
        def one_more(*path):
            return lambda: self.graph.at(*path).mails.extend(mails("i", 1))

        faults = {
            "a second draft": lambda: self.graph.at("Drafts").mails.extend(mails("s", 1)),
            "the same draft twice": one_more("Drafts"),
            "an extra one elsewhere": one_more("Inbox"),
            "a missing one": lambda: self.graph.at("Inbox").mails.pop(),
            "a folder missing": lambda: self.graph.folders.remove(self.graph.at("Projekte", "2024")),
            "an empty folder missing": lambda: self.imap.add(["Leer"]),
            "a folder with more than its list": lambda: self.graph.at("Inbox").more.update(totalItemCount=99),
            "a read mark": lambda: self.graph.at("Inbox").mails.__setitem__(0, mail("<i1@example.com>", flags="")),
        }
        self.graph.at("Drafts").mails += mails("i", 1)
        for what, fault in faults.items():
            with self.subTest(what):
                before = copy.deepcopy((self.graph.folders, self.imap.folders))
                fault()
                self.assertNotIn(self.DRAFT, self.run_all(1))
                self.graph.folders, self.imap.folders = before
        self.assertIn(self.DRAFT, self.run_all())
        self.graph.at("Drafts").mails.clear()
        one_more("Drafts", "below")()
        self.assertIn("RESULT: NOT the same", self.run_all(1))

    def run_all(self, code=0):
        self.run_count("source")
        self.run_count("dest")
        return self.run_count("compare", code=code)

    def test_a_folder_missing(self):
        self.graph.folders.remove(self.graph.at("Grüße"))
        shown = self.compare(1, "folder-03 source 2, destination 0, missing 2, extra 0, no folder at the destination")
        self.assertIn("folders without a partner 1", shown)

    def test_an_empty_folder_missing(self):
        self.imap.add(["Leer"])
        self.compare(1, "folder-04 source 0, destination 0, missing 0, extra 0, no folder at the destination")

    def test_a_folder_empty_at_the_destination(self):
        self.graph.at("Projekte", "2024").mails.clear()
        self.compare(1, "folder-05 source 7, destination 0, missing 7, extra 0")

    def test_one_message_id_twice_at_the_source_and_once_at_the_destination(self):
        self.graph.at("Zettel").mails.pop()
        self.compare(1, "folder-06 source 4, destination 3, missing 1, extra 0")

    def test_a_message_without_an_id_missing(self):
        del self.graph.at("Zettel").mails[0]
        self.compare(1, "folder-06 source 4, destination 3, missing 1, extra 0")

    def test_a_message_without_an_id_that_gets_one(self):
        folder = self.graph.at("Zettel").mails
        folder[0] = mail("<made-up@example.com>")
        self.compare(0, "messages without a Message-ID that got one at the destination 1")
        folder[1] = mail("<made-up-2@example.com>", flags="")
        self.compare(1, "messages without a Message-ID that got one at the destination 2",
                     "other read mark 1, other received date 0", result="RESULT: every message is there")
        # One too many stays one too many.
        folder.append(mail("<made-up-3@example.com>"))
        self.compare(1, "folder-06 source 4, destination 5, missing 0, extra 1")

    def test_other_ids_do_not_pass_for_a_message_without_an_id(self):
        folder = self.graph.at("Zettel").mails
        folder[0] = mail("<made-up@example.com>", date="05-Jan-2026 10:00:02 +0300")
        self.compare(1, "folder-06 source 4, destination 4, missing 1, extra 1")
        folder[0] = mail("<twice@example.com>")  # a third copy
        self.compare(1, "folder-06 source 4, destination 4, missing 1, extra 1")
        folder[0] = mail("<made-up@example.com>", date="")
        self.compare(1, "folder-06 source 4, destination 4, missing 1, extra 1")
        del folder[0]
        self.graph.at("Inbox").mails += [mail("<made-up@example.com>")]  # another folder
        self.compare(1, "folder-01 source 8, destination 9, missing 0, extra 1",
                     "folder-06 source 4, destination 3, missing 1, extra 0")

    def test_the_last_page_of_messages_lost(self):
        self.graph.fault = lambda path, skip: "last page lost" if path.endswith("/messages") and skip == 3 else None
        self.compare(1, "folder-01 source 8, destination 6, missing 2, extra 0, the folder holds more than its list shows",
                     "folder-05 source 7, destination 6, missing 1, extra 0, the folder holds more than its list shows")

    def test_a_second_copy_on_a_lost_page_does_not_hide(self):
        # Without the number that the folder itself gives, both sides would look the same.
        self.graph.at("Sent Items").mails += mails("s", 2)
        self.graph.at("Sent Items").mails[3:3] = []
        self.graph.page = 4
        self.graph.fault = lambda path, skip: "last page lost" if path == "/id-1=/messages" else None
        self.compare(1, "folder-02 source 4, destination 4, missing 0, extra 0, the folder holds more than its list shows")

    def test_the_last_page_of_folders_lost(self):
        for name in ("Akte 1", "Akte 2", "Akte 3", "Akte 4"):
            self.imap.add(["Projekte", name])
            self.graph.at("Projekte", name)
        self.graph.fault = lambda path, skip: "last page lost" if path.endswith("/childFolders") else None
        self.assertIn("folders that were not listed 2", self.compare(
            1, *[f"folder-{n:02} source 0, destination 0, missing 0, extra 0, no folder at the destination"
                 for n in (8, 9)]))

    def test_a_lost_folder_that_only_the_destination_has(self):
        for name in ("Akte 1", "Akte 2", "Akte 3"):
            self.graph.at("Projekte", name)
        self.graph.at("Projekte", "Akte 3").mails += mails("other", 1)
        self.graph.fault = lambda path, skip: "last page lost" if path.endswith("/childFolders") else None
        self.assertIn("folders that were not listed 1", self.compare(1))

    def test_a_folder_below_another_parent(self):
        self.graph.at("Projekte", "2024").path = ("Grüße", "2024")
        self.compare(1, "folder-05 source 7, destination 0, missing 7, extra 0, no folder at the destination",
                     "folder-07 source 0, destination 7, missing 0, extra 7, no folder at the source")

    def test_composed_and_decomposed_names_are_one(self):
        self.graph.at("Grüße").path = ("Gru\u0308ße",)
        self.compare(0)
        del self.graph.at("Gru\u0308ße").mails[0]
        self.compare(1, "folder-03 source 2, destination 1, missing 1, extra 0")

    def test_the_inbox_in_any_letter_case(self):
        some = self.imap.folders.pop("INBOX")
        for name in ("Inbox", "inbox", "InBoX"):
            self.imap.folders[name] = some
            self.compare(0)
            del self.imap.folders[name]
        self.imap.folders.update(INBOX=some, Inbox=some)  # listed twice, still one folder
        self.compare(0)
        del self.imap.folders["Inbox"]
        self.imap.add(["inbox", "Sub"], mails("x", 1))
        self.graph.at("Inbox", "Sub").mails += mails("x", 1)
        self.compare(0)
        self.graph.at("Inbox").mails.pop()
        self.compare(1, "folder-01 source 8, destination 7, missing 1, extra 0")

    def test_other_letter_case_is_another_folder(self):
        self.graph.at("Grüße").path = ("grüße",)
        self.compare(1, "folder-03 source 2, destination 0, missing 2, extra 0, no folder at the destination",
                     "folder-07 source 0, destination 2, missing 0, extra 2, no folder at the source")

    def test_the_standard_folders_are_found_by_their_fixed_name(self):
        # A mailbox in German, and the names that WorkMail gives.
        with mock.patch.dict(STANDARD, inbox="Posteingang", sentitems="Gesendete Elemente", junkemail="Junk-E-Mail"):
            self.graph.at("Inbox").path, self.graph.at("Sent Items").path = ("Posteingang",), ("Gesendete Elemente",)
            self.graph.at("Junk Email").path = ("Junk-E-Mail",)
            self.imap.add(["Junk E-mail"], mails("j", 1))
            self.graph.at("Junk-E-Mail").mails += mails("j", 1)
            self.compare(0)

    def test_a_second_folder_with_a_standard_name_is_the_wrong_place(self):
        self.graph.at("Sent").mails, self.graph.at("Sent Items").mails = self.graph.at("Sent Items").mails, []
        self.compare(1, "folder-02 source 4, destination 0, missing 4, extra 0",
                     "folder-07 source 0, destination 4, missing 0, extra 4, no folder at the source")

    def test_search_folders_and_hidden_folders(self):
        self.graph.folders += [
            Folder(["Unread"], mails("i", 3), **{"@odata.type": "#microsoft.graph.mailSearchFolder"}),
            Folder(["Settings"], isHidden=True, totalItemCount=4)]
        self.compare(0)
        self.graph.at("Settings").mails += mails("i", 1)
        self.compare(1, "folder-07 source 0, destination 1, missing 0, extra 1, no folder at the source")

    def differ(self, read, date):
        shown = self.compare(1, f"other read mark {read}, other received date {date}", result=(
            f"RESULT: every message is there, but read marks differ for {read} and received dates for {date}."))
        self.assertIn("missing 0, extra 0", shown)

    def test_other_read_marks_and_dates_are_not_the_same(self):
        inbox = self.graph.at("Inbox").mails
        good = inbox[:]
        inbox[0] = good[0]._replace(flags="")
        self.differ(1, 0)
        inbox[1] = good[1]._replace(date="06-Jan-2026 10:00:00 +0300")
        self.differ(1, 1)
        inbox[0] = good[0]
        for date in ("05-Jan-2026 10:00:02 +0300", "05-Jan-2026 10:00:00 +0000", "05-Jan-2026 09:00:00 +0300", ""):
            inbox[1] = good[1]._replace(date=date)
            self.differ(0, 1)
        # The same moment, and one second beside it.
        for date in ("05-Jan-2026 07:00:00 +0000", " 5-Jan-2026 10:00:01 +0300", "04-Jan-2026 23:00:00 -0800"):
            inbox[1] = good[1]._replace(date=date)
            self.compare(0)

    def test_dates_of_messages_with_the_same_id_or_none(self):
        folder = self.graph.at("Zettel").mails
        for at in (0, 3):
            good = folder[at]
            folder[at] = good._replace(date="06-Jan-2026 10:00:00 +0300")
            self.differ(0, 1)
            folder[at] = good._replace(flags="")
            self.differ(1, 0)
            folder[at] = good
        # One copy is lost, and the other one has a wrong date. Then the other way round.
        folder[3] = folder[3]._replace(date="06-Jan-2026 10:00:00 +0300")
        lost = folder.pop(2)
        self.compare(1, "folder-06 source 4, destination 3, missing 1, extra 0",
                     "other read mark 0, other received date 1")
        folder += [lost._replace(date="07-Jan-2026 10:00:00 +0300"), lost._replace(date="08-Jan-2026 10:00:00 +0300")]
        self.compare(1, "folder-06 source 4, destination 5, missing 0, extra 1",
                     "other read mark 0, other received date 2")
        folder[2:] = [lost, good]
        # The order at the destination says nothing.
        self.imap.folders["Zettel"][1][2] = mail("<twice@example.com>", date="01-Jan-2026 10:00:00 +0300")
        folder.append(folder.pop(2)._replace(date="01-Jan-2026 10:00:00 +0300"))
        self.compare(0)

    def test_compare_wants_the_later_count_of_the_destination(self):
        self.run_count("source")
        self.run_count("dest")
        for older, name in (("2026-01-01 10:00:00 UTC", "dest"), ("2026-01-01 09:59:59 UTC", "source")):
            count.save(self.dir, name + ".json", {**json.loads((self.dir / f"{name}.json").read_text()),
                                                  "counted": older})
            self.assertEqual("dest.json is older" in self.run_count("compare", code=3 if name == "dest" else 0),
                             name == "dest")

    def test_two_source_folders_with_one_path(self):
        for wire, names in (("Projekte//2024", ["Projekte/2024", "Projekte//2024"]),
                            ("Grüße", ["Gr&APwA3w-e", "Grüße"])):
            self.imap.folders[wire] = ["", mails("second", 4)]
            self.assertIn("two folders have the same path", self.run_count("source", code=3))
            self.assertEqual(self.stopped(), names)
            del self.imap.folders[wire]
        self.compare(0)

    def test_standard_folders_in_other_words(self):
        for name, target in (("Spam", "Junk Email"), ("Entwürfe", "Drafts"), ("Entwu\u0308rfe", "Drafts"),
                             ("BIN", "Deleted Items"), ("Junk Mail", "Junk Email")):
            self.imap.add([name], mails("w", 2))
            self.graph.at(target).mails += mails("w", 2)
            self.compare(0)
            self.graph.at(target).mails.clear()
            del self.imap.folders[count.to_utf7(name).decode()]
        self.imap.folders["Sent Messages"] = self.imap.folders.pop("Sent")
        self.compare(0)

    def test_nothing_at_both_sides_is_no_result(self):
        self.imap.folders, self.graph.folders = {}, [Folder([name]) for name in STANDARD.values()]
        self.imap.add(["INBOX"])
        self.run_count("source")
        self.run_count("dest")
        self.assertIn("nothing to compare", self.run_count("compare", code=3))

    def test_names_are_only_in_the_private_files(self):
        self.compare(0)
        rows = json.loads((self.dir / "compare.json").read_text(encoding="utf-8"))
        self.assertEqual(rows[2]["names"], [[["Grüße"]], [["Grüße"]]])
        for file in self.dir.iterdir():
            self.assertEqual(file.stat().st_mode & 0o777, 0o600)

    def test_a_person_finds_the_message(self):
        inbox, notes = self.graph.at("Inbox").mails, self.graph.at("Zettel").mails
        inbox[2] = mail("<other@example.com>")
        inbox[3], inbox[4] = inbox[3]._replace(flags=""), inbox[4]._replace(date="")
        del notes[0]
        self.compare(1, "folder-01 source 8, destination 8, missing 1, extra 1",
                     "folder-06 source 4, destination 3, missing 1, extra 0")
        rows = json.loads((self.dir / "compare.json").read_text(encoding="utf-8"))
        found = {what: [m["messageId"] for m in rows[0][what]]
                 for what in ("missing", "extra", "other_read_mark", "other_date")}
        # As `report.csv` writes it: without the angle brackets.
        self.assertEqual(found, {"missing": ["i3@example.com"], "extra": ["other@example.com"],
                                 "other_read_mark": ["i4@example.com"], "other_date": ["i5@example.com"]})
        self.assertEqual(rows[0]["missing"][0]["date"], "2026-01-05T07:00:00Z")
        self.assertEqual(rows[0]["missing"][0]["sha256"], hashlib.sha256(b"<i3@example.com>").hexdigest())
        self.assertEqual([m["messageId"] for m in rows[5]["missing"]], ["subject: hunter2"])

    def test_spaces_around_an_id_do_not_count(self):
        self.imap.folders["INBOX"][1][0] = mail("  <i1@example.com>  ")
        self.compare(0)

    def test_the_numbers_for_the_record(self):
        big = mail("<big@example.com>", flags="\\Flagged", body="x" * 1_460_000)
        self.imap.folders["INBOX"][1].append(big)
        self.graph.at("Inbox").mails.append(big)
        self.graph.attached = {"i1@example.com", "big@example.com"}
        shown = self.run_count("source")
        self.assertIn("source: folders 7, messages 27, megabytes 1.5\n  of these for compare: folders 6, messages 26,",
                      shown)
        self.assertIn("read 26, without a Message-ID 2, with the Message-ID of another one 1", shown)
        self.assertIn("destination: folders 9, messages 26\n  read 25, with attachments 2, without a Message-ID 2",
                      self.run_count("dest"))

    def test_the_folder_numbers_are_the_ones_of_source(self):
        self.graph.folders.remove(self.graph.at("Grüße"))
        self.run_count("source")
        file = json.loads((self.dir / "source.json").read_text(encoding="utf-8"))
        for folder in file["folders"]:
            if "nr" in folder:
                folder["nr"] += 40
        count.save(self.dir, "source.json", file)
        self.run_count("dest")
        self.assertIn("folder-43 source 2, destination 0", self.run_count("compare", code=1))


class Broken(Compare):
    """A listing that ends half way is an error, never a smaller count."""

    def setUp(self):
        super().setUp()
        self.run_count("source")
        self.run_count("dest")

    def no_result(self, command, text):
        self.assertIn(text, self.run_count(command, code=3))
        self.assertIn("is missing", self.run_count("compare", code=3))  # the old count is not used

    def test_dest(self):
        messages = lambda fault: lambda path, skip: fault if path.endswith("/messages") and skip else None  # noqa: E731
        for fault, text in ((500, "500 SomeCode, 3 times"), (404, "404 SomeCode"), (403, "403 SomeCode"),
                            (302, "302 SomeCode"), ("cut", "nothing that can be read"), ("other host", "leads nowhere")):
            with self.subTest(fault):
                self.graph.fault = messages(fault)
                self.no_result("dest", text)
                self.run_count("dest", code=3)
                self.assertEqual(self.stopped(), [["Inbox"]])
        self.graph.fault = lambda path, skip: 503 if path.endswith("/childFolders") else None
        self.no_result("dest", "503 SomeCode, 3 times")
        folder = f"id-{self.graph.folders.index(self.graph.at('Projekte'))}="
        self.graph.fault = lambda path, skip: 503 if path == f"/{folder}/childFolders" else None
        self.run_count("dest", code=3)
        self.assertEqual(self.stopped(), [["Projekte"]])
        self.graph.fault = lambda path, skip: "the same link again" if path.endswith("/messages") else None
        self.no_result("dest", "leads nowhere")
        self.graph.fault = lambda path, skip: None
        self.run_count("dest")
        self.assertFalse((self.dir / "stopped.json").exists())

    def test_dest_with_folders_that_have_no_end(self):
        real, made = count.Graph.pages, itertools.count()

        def pages(graph, path):
            # Each folder has one below it, for ever.
            found = [{"id": f"x{next(made)}", "displayName": "x", "childFolderCount": 1}]
            return found if "childFolders" in path or path.startswith("/mailFolders?") else real(graph, path)

        with mock.patch.object(count.Graph, "pages", pages):
            self.no_result("dest", "the folders have no end")

    def test_dest_goes_on_after_a_short_fault(self):
        faults = [429, 503, 429, 504]
        self.graph.fault = lambda path, skip: faults.pop() if faults and len(self.graph.log) % 2 else None
        self.compare(0)
        self.assertEqual(faults, [])

    def test_dest_that_lists_a_message_twice(self):
        self.graph.fault = lambda path, skip: None
        real, count_pages = count.Graph.ask, []

        def ask(graph, url, *args, **more):
            page = real(graph, url, *args, **more)
            if "/messages" in url:
                count_pages.append(page)
                if len(count_pages) == 2:
                    page["value"][0] = count_pages[0]["value"][0]
            return page

        with mock.patch.object(count.Graph, "ask", ask):
            self.no_result("dest", "an item twice")

    def test_source(self):
        for name, faults, text in (
            ("UID FETCH", [None, None, "NO [LIMIT] hunter2 box@old.example.com"], "FETCH was refused [LIMIT]"),
            ("UID FETCH", [None, "BAD hunter2"], "FETCH was refused"),
            ("UID FETCH", [None, "drop"], "the connection ended at FETCH"),
            ("UID FETCH", [None, "short"], "FETCH left out a message"),
            ("UID FETCH", [None, "no date"], "an answer to FETCH has a part missing"),
            ("UID SEARCH", [None, "short"], "says one number and lists another"),
            ("UID SEARCH", ["NO hunter2"], "SEARCH was refused"),
            ("EXAMINE", [None, "NO [NOPERM] hunter2"], "opening a folder was refused [NOPERM]"),
            ("LIST", ["NO hunter2"], "the folder list was refused"),
            ("LIST", ["drop"], "the connection ended at the folder list"),
        ):
            with self.subTest(name=name, faults=faults):
                self.imap.faults = {name: list(faults)}
                self.no_result("source", text)
                self.imap.faults = {}
                self.run_count("source")

    def test_source_that_changed_and_source_that_did_not(self):
        self.assertIn("other messages 0, with other flags 0", self.run_count("source"))
        some = self.imap.folders["INBOX"][1]
        good = some[0]
        some[0] = good._replace(flags="")
        self.assertIn("other messages 0, with other flags 1", self.run_count("source"))
        some[0] = good
        self.run_count("source")
        for other in (good._replace(date="05-Jan-2026 10:00:09 +0300"), good._replace(mime=good.mime + b"x")):
            some[0] = other
            self.assertIn("other messages 1, with other flags 0", self.run_count("source"))
            some[0] = good
            self.run_count("source")
        del self.imap.folders["Projekte/2024"]
        self.assertIn("other messages 1, with other flags 0", self.run_count("source"))

    def test_folder_names_as_literals(self):
        self.imap.faults = {"LIST": ["literal"]}
        self.assertIn("folders 7, messages 26", self.run_count("source"))

    def test_a_stop_at_the_source_names_the_folder(self):
        self.imap.faults = {"EXAMINE": [None, None, "NO [NOPERM] hunter2"]}
        self.assertIn("refused [NOPERM]. stopped.json in LIVE_DIR names the folder", self.run_count("source", code=3))
        self.assertEqual(self.stopped(), [["Grüße"]])
        self.assertEqual((self.dir / "stopped.json").stat().st_mode & 0o777, 0o600)
        self.run_count("source")
        self.assertFalse((self.dir / "stopped.json").exists())


# The cases of `Compare` run once.
for name in [name for name in vars(Compare) if name.startswith("test_")]:
    setattr(Broken, name, None)


REAL_SET = count.SETS["main"]


class Make(Case):
    SET = [(("INBOX",), 6, 2, 1000, 5000), (("Grüße",), 3, 0, 0, 0), (("Grüße", "V 1.2"), 5, 1, 9000, 9000)]

    def setUp(self):
        super().setUp()
        patch = mock.patch.dict(count.SETS, main=self.SET, large=[(("large",), 1, 1, 50_000, 50_000)])
        patch.start()
        self.addCleanup(patch.stop)
        self.imap.add(["INBOX"], mails("old", 2))

    def held(self):
        return {name: len(some) for name, (_, some) in self.imap.folders.items()}

    FULL = {"INBOX": 8, "Gr&APwA3w-e": 3, "Gr&APwA3w-e/V 1.2": 5, "large": 1}

    def test_it_needs_the_flag(self):
        self.assertIn("--test-mailbox", self.run_count("make", code=2))
        self.assertEqual(self.imap.log, [])

    def test_the_same_bytes_at_every_start_and_the_same_count_twice(self):
        self.run_count("make", "--test-mailbox")
        self.assertEqual(self.held(), self.FULL)
        first = dict(self.imap.folders)
        shown = [self.run_count("source") for _ in range(2)]
        self.assertIn(shown[0], shown[1])
        self.assertIn("source: folders 4, messages 17", shown[0])
        self.assertIn("other messages 0, with other flags 0", shown[1])
        self.imap.folders = {}
        self.imap.add(["INBOX"], mails("old", 2))
        self.run_count("make", "--test-mailbox")
        self.assertEqual(self.imap.folders, first)

    def test_look_escapes_what_a_message_says(self):
        mail = email.message.EmailMessage()
        mail["Subject"] = "<script>subject</script>"
        mail.set_content("<script>text</script>")
        mail.add_attachment(b"x", maintype="application", subtype="octet-stream", filename="a<script>file</script>b")
        inner = email.message.EmailMessage()
        inner["Subject"] = "<script>inside</script>"
        inner.set_content("x")
        mail.add_attachment(inner)
        row = count.look_row(1, ("<script>folder</script>",), "", 0, mail)
        self.assertNotIn("<script>", row)
        for word in ("subject", "text", "file", "inside", "folder"):
            self.assertIn(f"&lt;script&gt;{word}&lt;/script&gt;", row)

    def test_look_writes_a_page_for_a_person(self):
        self.assertIn("look: 14 messages", self.run_count("look"))
        self.assertEqual(stat.S_IMODE((self.dir / "look.html").stat().st_mode), 0o600)
        page = (self.dir / "look.html").read_text(encoding="utf-8")
        self.assertIn("Grüße / V 1.2", page)
        for special in ("made-up signature", "the message inside", "One dot", "data:image/png;base64,", "für Jürgen"):
            self.assertIn(special, page)
        files = [part for *_, mime in count.invented("main") for part in email.message_from_bytes(mime).walk()
                 if str(part.get_filename()).endswith(".bin")]
        self.assertEqual(len(files), 3)
        for file in files:
            data = file.get_payload(decode=True)
            self.assertIn(f"{file.get_filename()}</b>, {len(data):,} bytes, {hashlib.sha256(data).hexdigest()}", page)
        self.assertEqual(self.imap.log, [])

    def test_look_takes_twenty_of_the_real_set(self):
        with mock.patch.dict(count.SETS, main=REAL_SET):
            self.assertIn("look: 20 messages", self.run_count("look"))
        page = (self.dir / "look.html").read_text(encoding="utf-8")
        for path, *_ in REAL_SET:
            self.assertIn(f"<td>{' / '.join(path)}</td>", page)
        self.assertIn("10,000,000 bytes", page)

    def once(self, held=None):
        """Every message of the set is there once."""
        self.assertEqual(self.held(), held or self.FULL)
        ids = [re.search(rb"Message-ID: (\S+)", m.mime)[1] for _, some in self.imap.folders.values() for m in some]
        self.assertEqual(len(ids), len(set(ids)))

    def test_a_second_start_puts_in_what_is_not_there(self):
        self.assertIn("before the first message: 0 of 15 of the set are there. Other messages in the Inbox 2, in the "
                      "other folders of the set 0", self.run_count("make", "--test-mailbox"))
        complete = json.dumps(self.held())
        shown = self.run_count("make", "--test-mailbox")
        self.assertIn("before the first message: 15 of 15", shown)
        self.assertIn("main: put 0 messages, 0.0 megabytes into 3 folders in 0.0 minutes, 14 were there before", shown)
        self.assertEqual(json.dumps(self.held()), complete)
        # A few are gone, a folder too, and somebody else's mail came in: it stays and passes for none of the set.
        gone = [self.imap.folders["INBOX"][1].pop(at) for at in (6, 3)]
        self.imap.folders["Gr&APwA3w-e"][1][:] = mails("own", 3)
        del self.imap.folders["Gr&APwA3w-e/V 1.2"]
        shown = self.run_count("make", "--test-mailbox")
        self.assertIn("5 of 15 of the set are there. Other messages in the Inbox 2, in the other folders of the set 3",
                      shown)
        self.assertIn("main: put 10 messages", shown)
        self.once({**self.FULL, "Gr&APwA3w-e": 6})
        for one in gone:
            self.assertIn(one, self.imap.folders["INBOX"][1])

    def test_a_message_of_the_set_that_is_there_twice(self):
        self.run_count("make", "--test-mailbox")
        self.imap.folders["Gr&APwA3w-e"][1] *= 2
        self.assertIn("twice. Nothing was changed", self.run_count("make", "--test-mailbox", code=3))
        self.assertEqual(self.stopped(), [["Grüße"]])

    def test_a_folder_of_the_set_that_cannot_be_used(self):
        self.imap.add(["Grüße"], attributes="\\Noselect")
        self.assertIn("cannot hold mail. Nothing was changed", self.run_count("make", "--test-mailbox", code=3))
        self.assertEqual(self.held(), {"INBOX": 2, "Gr&APwA3w-e": 0})

    def test_a_server_that_splits_a_name_of_the_set(self):
        self.imap.separator = "."
        self.assertIn("splits a folder name of the set. Nothing was changed",
                      self.run_count("make", "--test-mailbox", code=3))
        self.assertEqual(self.held(), {"INBOX": 2})

    def test_empty_folders_of_the_set_are_used(self):
        self.imap.add(["Grüße"])
        self.run_count("make", "--test-mailbox")
        self.assertEqual(self.held(), self.FULL)

    def test_five_more(self):
        self.run_count("make", "--test-mailbox", "--set", "later")
        self.assertEqual(self.held(), {"INBOX": 2, "later": 5})

    def test_a_lost_connection_doubles_and_loses_nothing(self):
        self.imap.faults = {"APPEND": [None, "drop", None, "land and drop", None, "drop", "drop"]}
        self.run_count("make", "--test-mailbox")
        self.once()

    def test_a_server_that_is_away_for_a_moment(self):
        real = count.time.sleep

        def sleep(seconds):
            # The first wait is after the lost connection: then nobody answers twice.
            self.imap.away, count.time.sleep = 1, real

        self.imap.faults = {"APPEND": [None, "drop"]}
        with mock.patch.object(count.time, "sleep", sleep):
            self.run_count("make", "--test-mailbox")
        self.assertEqual(self.imap.away, 0)
        self.once()

    def test_other_mail_does_not_pass_for_a_lost_message(self):
        self.imap.faults = {"APPEND": [None, None, "drop, and other mail comes in"]}
        self.run_count("make", "--test-mailbox")
        self.once({**self.FULL, "INBOX": 9})

    def test_a_refusal_that_passes(self):
        self.imap.faults = {"APPEND": [None, "NO [UNAVAILABLE] hunter2", "NO hunter2"]}
        self.run_count("make", "--test-mailbox")
        self.once()

    def test_a_refusal_that_stays_stops_and_the_next_start_goes_on(self):
        self.imap.faults = {"APPEND": [None] * 7 + ["NO [OVERQUOTA] hunter2"] * 3}
        shown = self.run_count("make", "--test-mailbox", code=3)
        self.assertIn("refused [OVERQUOTA], 3 times. 7 messages of main were put. Start make again: it goes on from here. "
                      "stopped.json in LIVE_DIR names the folder", shown)
        self.assertEqual(self.stopped(), [["Grüße"]])
        self.assertIn("7 of 15 of the set are there", self.run_count("make", "--test-mailbox"))
        self.once()

    def test_the_end_is_counted(self):
        real = count.read_folder

        def short(server, name):
            found = real(server, name)
            return found[:-1] if name.endswith(b"1.2") else found

        with mock.patch.object(count, "read_folder", short):
            self.assertIn("does not hold every message of the set once", self.run_count("make", "--test-mailbox", code=3))
        self.assertEqual(self.stopped(), [["Grüße", "V 1.2"]])

    def test_the_large_message_may_be_refused(self):
        for faults, text in ((["NO [TOOBIG] hunter2"], "refused [TOOBIG]\n"), (["NO hunter2"] * 3, "refused, 3 times"),
                             (["drop"] * 3, "ended at APPEND")):
            self.imap.folders = {}
            self.imap.add(["INBOX"])
            self.imap.faults = {"APPEND": [None] * 14 + faults}
            shown = self.run_count("make", "--test-mailbox")
            self.assertRegex(shown, "large: not accepted. .*" + re.escape(text))
            self.assertNotIn("stopped.json", shown)
            self.assertFalse((self.dir / "stopped.json").exists())
            self.assertEqual(self.held(), {**self.FULL, "INBOX": 6, "large": 0})


class RealSets(unittest.TestCase):
    def test_the_main_set_is_the_one_of_the_plan(self):
        rows = count.SETS["main"]
        self.assertEqual((len(rows), sum(r[1] for r in rows), sum(r[2] for r in rows)), (12, 2000, 200))
        self.assertEqual(max(len(r[0]) for r in rows), 3)
        self.assertGreater(max(r[1] for r in rows), 1000)
        for n, (path, *_) in enumerate(rows):
            self.assertTrue(len(path) == 1 or path[:-1] in [r[0] for r in rows[:n]], "a parent comes first")
        found = list(count.invented("main"))
        self.assertEqual(collections.Counter(m[0] for m in found), {r[0]: r[1] for r in rows})
        ids = [re.search(rb"^Message-ID: (\S+)\r$", m[3], re.M)[1] for m in found]
        self.assertEqual(ids[0], b"<main-0001@count.example.com>")
        self.assertEqual(len(set(ids)), 2000)
        text = b"".join(m[3] for m in found)
        self.assertNotRegex(text[:200_000], rb"[^\r]\n")
        for part, number in ((b"multipart/signed", 1), (b"message/rfc822", 1), (b"multipart/related", 1),
                             (b'filename="file-', 200)):
            self.assertEqual(text.count(part), number, part)
        self.assertEqual({int(m[2][8:12]) for m in found}, set(range(2015, 2027)))
        self.assertEqual(len({m[2][-6:-1] for m in found}), 6)
        self.assertEqual({flag for m in found for flag in m[1].split()}, {"\\Seen", "\\Flagged", "\\Answered"})
        [large] = count.invented("large")
        self.assertAlmostEqual(len(large[3]), 37_000_000, delta=100_000)

    def test_names_on_the_wire(self):
        for name, wire in (("Grüße", b"Gr&APwA3w-e"), ("A&B", b"A&-B"), ("日本語", b"&ZeVnLIqe-"), ("a😀", b"a&2D3eAA-")):
            self.assertEqual((count.to_utf7(name), count.from_utf7(wire)), (wire, name))


class Outside(Case):
    def start(self, *args, **env):
        everything = {**os.environ, **{k: v for k, v in env.items()}}
        done = subprocess.run([sys.executable, "-B", COUNT, *args], capture_output=True, text=True,
                              env={k: v for k, v in everything.items() if v is not None})
        for private in ("hunter2", "example.com", "Traceback", str(self.dir)):
            self.assertNotIn(private, done.stdout + done.stderr)
        return done.returncode, done.stdout + done.stderr

    def test_a_missing_variable_is_named(self):
        for command, names in (("source", [n for n in self.env if n.startswith(("LIVE_WORKMAIL", "LIVE_DIR"))]),
                               ("dest", [n for n in self.env if n.startswith(("LIVE_GRAPH", "LIVE_DIR"))])):
            for name in names:
                code, text = self.start(command, **{name: None})
                self.assertEqual((code, text.count(f"missing variable: {name}\n")), (2, 1), text)

    def test_wrong_use(self):
        for args in ((), ("sideways",), ("source", "box@old.example.com"), ("make", "--test-mailbox", "--set", "none")):
            code, text = self.start(*args)
            self.assertEqual((code, "usage" in text), (2, True), text)

    def test_a_wrong_password_and_a_wrong_secret(self):
        code, text = self.start("source", LIVE_WORKMAIL_PASSWORD="hunter2")
        self.assertEqual((code, "refused [AUTHENTICATIONFAILED]" in text), (3, True), text)
        code, text = self.start("dest", LIVE_GRAPH_CLIENT_SECRET="hunter2")
        self.assertEqual((code, "401 invalid_client" in text), (3, True), text)

    def test_an_error_nobody_thought_of_shows_only_its_kind(self):
        with mock.patch.object(count, "live_dir", side_effect=KeyError("box@old.example.com")):
            self.assertRegex(self.run_count("source", code=3), "stopped by KeyError at line [0-9]+, no result")

    def test_tls_is_checked(self):
        code, text = self.start("source", COUNT_TEST_CA=None)
        self.assertEqual((code, "SSLCertVerificationError" in text), (3, True), text)
        code, text = self.start("dest", COUNT_TEST_GRAPH=self.graph.url.replace("localhost", "127.0.0.1"))
        self.assertEqual((code, "certificate of the server is not accepted" in text), (3, True), text)

    def test_a_test_address_outside_this_computer_is_refused(self):
        for env in ({"COUNT_TEST_IMAP": "mail.example.com:993"}, {"COUNT_TEST_IMAP": "localhost@mail.example.com:993"}):
            self.assertEqual(self.start("source", **env)[0], 2)
        self.assertEqual(self.start("dest", COUNT_TEST_GRAPH="https://graph.example.com")[0], 2)

    def test_the_test_authority_is_never_trusted_for_a_real_server(self):
        with mock.patch.object(count.ssl, "create_default_context") as made:
            count.tls(None)
            made.assert_called_once_with(cafile=None)

    def other(self, **more):
        """The variables of an old mailbox at another IMAP server, and none of WorkMail."""
        return {**{n: None for n in self.env if n.startswith(("LIVE_WORKMAIL", "COUNT_TEST"))},
                "LIVE_IMAP_HOST": "localhost", "LIVE_IMAP_PORT": str(self.imap.server_address[1]),
                "LIVE_IMAP_ACCOUNT": OLD, "LIVE_IMAP_PASSWORD": PASSWORD, "LIVE_IMAP_CA_FILE": str(self.tls / "ca.pem"),
                **more}

    def test_any_imap_server(self):
        self.imap.add(["INBOX"], mails("i", 3))
        code, text = self.start("source", **self.other())
        self.assertEqual((code, "source: folders 1, messages 3" in text), (0, True), text)
        self.assertIn("old mailbox: at the server of LIVE_IMAP_HOST\n", text)
        self.assertNotIn("WorkMail", text)
        self.assertNotIn("TEST", text)
        # Empty values, as in the example file, are none.
        code, text = self.start("source", **self.other(LIVE_WORKMAIL_REGION="", LIVE_WORKMAIL_ACCOUNT=""))
        self.assertEqual(code, 0, text)

    def test_the_port_is_993_when_none_is_given(self):
        env = {k: v for k, v in self.other(LIVE_IMAP_PORT="").items() if v is not None}
        for name in [n for n in self.env if n.startswith("LIVE_WORKMAIL")]:
            del os.environ[name]
        with mock.patch.dict(os.environ, env), mock.patch.object(count.imaplib, "IMAP4_SSL", side_effect=OSError) as made:
            del os.environ["COUNT_TEST_IMAP"]
            self.run_count("source", code=3)
        self.assertEqual(made.call_args[0], ("localhost", 993))

    def test_a_port_that_is_none(self):
        for port in ("imap", "0", "65536", "+993"):
            code, text = self.start("source", **self.other(LIVE_IMAP_PORT=port))
            self.assertEqual((code, "LIVE_IMAP_PORT is no number from 1 to 65535" in text), (2, True), text)

    def test_exactly_one_old_mailbox(self):
        workmail = {n: self.env[n] for n in self.env if n.startswith("LIVE_WORKMAIL")}
        both = self.other(**workmail)
        none = {n: None for n in both if n.startswith(("LIVE_WORKMAIL", "LIVE_IMAP"))}
        for env in (both, {"LIVE_IMAP_HOST": "localhost"}, none):
            for command in (["source"], ["make", "--test-mailbox"]):
                code, text = self.start(*command, **env)
                self.assertEqual(code, 2, text)
                for name in ("LIVE_WORKMAIL_REGION", "LIVE_WORKMAIL_ACCOUNT", "LIVE_WORKMAIL_PASSWORD", "LIVE_IMAP_HOST",
                             "LIVE_IMAP_ACCOUNT", "LIVE_IMAP_PASSWORD"):
                    self.assertIn(name, text)
        self.assertEqual(self.imap.log, [])

    def test_a_missing_variable_of_the_other_server_is_named(self):
        for name in ("LIVE_IMAP_HOST", "LIVE_IMAP_ACCOUNT", "LIVE_IMAP_PASSWORD"):
            code, text = self.start("source", **self.other(**{name: None}))
            self.assertEqual((code, text.count(f"missing variable: {name}\n")), (2, 1), text)

    def test_tls_of_the_other_server_is_checked(self):
        code, text = self.start("source", **self.other(LIVE_IMAP_CA_FILE=None))
        self.assertEqual((code, "SSLCertVerificationError" in text), (3, True), text)
        # The certificate is for `localhost`.
        code, text = self.start("source", **self.other(LIVE_IMAP_HOST="127.0.0.1"))
        self.assertEqual((code, "SSLCertVerificationError" in text), (3, True), text)
        code, text = self.start("source", **self.other(LIVE_IMAP_CA_FILE="/no/such/file.pem"))
        self.assertEqual((code, "LIVE_IMAP_CA_FILE cannot be read as a file of certificates" in text), (2, True), text)
        self.assertEqual(self.imap.log, [])

    def test_only_known_regions(self):
        for region in ("eu-central-1", "x.example.com/"):
            code, text = self.start("source", LIVE_WORKMAIL_REGION=region)
            self.assertEqual((code, "LIVE_WORKMAIL_REGION is none of" in text), (2, True), text)

    def test_live_dir_is_private_and_outside_every_repository(self):
        with mock.patch.dict(os.environ, LIVE_DIR=os.path.relpath(self.dir)):
            self.assertIn("full path", self.run_count("source", code=2))
        self.dir.chmod(0o750)
        self.assertIn("read by others", self.run_count("source", code=2))
        self.dir.chmod(0o700)
        inner = self.dir / "a"
        inner.mkdir(0o700)
        (self.dir / ".git").write_text("gitdir: elsewhere")
        with mock.patch.dict(os.environ, LIVE_DIR=str(inner)):
            self.assertIn("inside a repository", self.run_count("source", code=2))
        with mock.patch.dict(os.environ, LIVE_DIR=str(self.dir / "none")):
            self.assertIn("mkdir -m 700", self.run_count("source", code=2))


if __name__ == "__main__":
    unittest.main()
