"""Tests of old-server.sh with a stand-in for Stalwart: python3 scripts/live/tests/test_old_server.py. Only on a Mac."""
import pathlib
import shlex
import signal
import socket
import subprocess
import sys
import tempfile
import time
import unittest

SCRIPT = pathlib.Path(__file__).resolve().parents[1] / "old-server.sh"
# It says its version, or answers a sign-in over TLS. Perl and its TLS module are part of macOS. Python would not do:
# it changes its own name in the list of processes, and old-server.sh knows its server by that name.
STAND_IN = r"""#!/bin/bash
[ "$1" != --version ] || { echo "stalwart VERSION"; exit; }
exec -a "$0" /usr/bin/perl -MIO::Socket::IP -MIO::Socket::SSL -e '
my @also = map { IO::Socket::IP->new(LocalHost => $_, LocalPort => 0, Listen => 5) || die "bind: $!" } split / /, "ALSO";
my $server = IO::Socket::SSL->new(LocalAddr => "127.0.0.1", LocalPort => PORT, Listen => 5, ReuseAddr => 1,
    SSL_cert_file => "cert.pem", SSL_key_file => "key.pem") || die "tls: $!";
while (1) {
    my $one = $server->accept || next;
    print $one "* OK\r\n";
    while (my $line = <$one>) {
        my ($tag, $word) = split / |\r/, $line;
        print $one "* CAPABILITY IMAP4rev1\r\n" if $word eq "CAPABILITY";
        print $one "* BYE\r\n" if $word eq "LOGOUT";
        print $one "$tag OK done\r\n";
        exit if $word eq "LOGOUT" && LAST;
    }
}' -- "$@"
"""


@unittest.skipUnless(sys.platform == "darwin", "old-server.sh is for a Mac")
class OldServer(unittest.TestCase):
    def setUp(self):
        place = tempfile.TemporaryDirectory()
        self.addCleanup(place.cleanup)
        self.folder = pathlib.Path(place.name).resolve() / "old server"
        self.folder.mkdir(mode=0o700)
        self.addCleanup(self.run_script, "stop", None)

    def run_script(self, what, code, path=""):
        # The tools of macOS only: the TLS of its Perl does not understand a newer Python.
        done = subprocess.run(["sh", str(SCRIPT), what, str(self.folder)], capture_output=True, text=True, timeout=120,
                              env={"PATH": path + "/usr/bin:/bin:/usr/sbin:/sbin"})
        if code is not None:
            self.assertEqual(done.returncode, code, done.stderr)
        return done

    def program(self, version="1.3.2", also="", port=0, last=0):
        text = STAND_IN.replace("VERSION", version).replace("ALSO", also).replace("PORT", str(port))
        text = text.replace("LAST", str(last))
        (self.folder / "stalwart").write_text(text)
        (self.folder / "stalwart").chmod(0o700)

    def ready(self, also, last=0):
        """A folder after the setup, with a stand-in that listens on 127.0.0.1 and on the addresses in `also`."""
        with socket.socket() as free:
            free.bind(("127.0.0.1", 0))
            port = free.getsockname()[1]
        subprocess.run(["/usr/bin/openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-subj", "/CN=localhost",
                        "-keyout", "key.pem", "-out", "cert.pem"], cwd=self.folder, check=True, capture_output=True)
        lines = {"HOST": "localhost", "PORT": port, "ACCOUNT": "a", "PASSWORD": "b", "CA_FILE": self.folder / "cert.pem"}
        self.values = "".join(f"LIVE_IMAP_{name}={shlex.quote(str(value))}\n" for name, value in lines.items())
        (self.folder / "values.env").write_text(self.values)
        self.program(also=also, port=port, last=last)

    def test_a_server_on_this_mac_only_is_good(self):
        self.ready("127.0.0.1 ::1")
        first = self.run_script("start", 0)
        self.assertIn("runs on this Mac only", first.stderr)
        self.assertEqual(first.stdout, self.values)
        again = self.run_script("start", 0)
        self.assertIn("it runs already", again.stderr)
        self.assertEqual(again.stdout, self.values)

    def test_a_server_on_all_addresses_is_stopped(self):
        for everywhere in ("0.0.0.0", "::"):
            self.ready(everywhere)
            done = self.run_script("start", 2)
            self.assertIn("listens on more than this Mac", done.stderr)
            self.assertEqual(done.stdout, "")
            self.assertFalse((self.folder / "pid").exists())

    def test_a_running_server_on_all_addresses_is_stopped_too(self):
        self.ready("0.0.0.0")
        server = subprocess.Popen([str(self.folder / "stalwart"), "--config", "x"], cwd=self.folder)
        self.addCleanup(server.wait)
        self.addCleanup(server.kill)
        (self.folder / "pid").write_text(f"{server.pid}\n")
        self.wait_for_port()
        done = self.run_script("start", 2)
        self.assertIn("listens on more than this Mac", done.stderr)
        self.assertEqual(server.wait(10), -signal.SIGTERM)

    def test_a_server_that_ended_is_not_judged_by_the_ports_of_others(self):
        self.ready("127.0.0.1", last=1)
        self.assertIn("no port of the server", self.run_script("start", 2).stderr)

    def test_without_an_answer_of_lsof_the_server_is_stopped(self):
        self.ready("127.0.0.1")
        tools = self.folder.parent / "tools"
        tools.mkdir()
        (tools / "lsof").write_text("#!/bin/sh\nexit 1\n")
        (tools / "lsof").chmod(0o700)
        self.assertIn("no port of the server", self.run_script("start", 2, f"{tools}:").stderr)
        self.assertFalse((self.folder / "pid").exists())

    def test_a_folder_others_can_read_is_refused(self):
        self.program()
        self.folder.chmod(0o755)
        self.assertIn("chmod 700", self.run_script("start", 2).stderr)

    def test_a_folder_in_a_repository_is_refused(self):
        self.program()
        (self.folder.parent / ".git").mkdir()
        self.assertIn("inside a repository", self.run_script("start", 2).stderr)

    def test_the_program_must_be_there_in_the_right_version(self):
        self.assertIn("the program is not there", self.run_script("start", 2).stderr)
        self.program(version="1.3.1")
        self.assertIn("not version 1.3.2", self.run_script("start", 2).stderr)

    def test_stop_leaves_a_process_of_someone_else_alone(self):
        other = subprocess.Popen(["/bin/sleep", "60"])
        self.addCleanup(other.wait)
        self.addCleanup(other.kill)
        (self.folder / "pid").write_text(f"{other.pid}\n")
        self.run_script("stop", 0)
        self.assertIsNone(other.poll())

    def wait_for_port(self):
        port = int(self.values.split("PORT=")[1].split("\n")[0])
        for _ in range(100):
            with socket.socket() as one:
                if one.connect_ex(("127.0.0.1", port)) == 0:
                    return
            time.sleep(0.1)
        self.fail("the stand-in does not listen")


if __name__ == "__main__":
    unittest.main()
