#!/bin/sh
# old-server.sh start <folder> | stop <folder>. A real mail server program, Stalwart, on this Mac only: the old mailbox
# of the recorded run. Test mail only.
#
# <folder> is outside every repository, has mode 0700 and holds the program as <folder>/stalwart. All that the server
# writes stays in it. macOS keeps the server from reaching any other computer and from writing anywhere else. That does
# not stop it from listening to them, so `start` looks at every port it listens on and stops it when one is open to them.
# `start` prints the lines for the values file on standard output, and all other words on standard error. A second
# `start` after a `stop` or a restart of the Mac goes on with the same mailbox and the same password.
set -eu
umask 077
version=1.3.2

say() { echo "old-server: $*" >&2; }
fail() { say "$*"; exit 2; }

[ $# = 2 ] || fail "usage: old-server.sh start|stop <folder>"
folder=$(cd "$2" 2>/dev/null && pwd -P) || fail "there is no folder $2. Make it with: mkdir -m 700"
[ "$(stat -f %Lp "$folder" 2>/dev/null)" = 700 ] || fail "others can read the folder: chmod 700, or this is no Mac"
above=$folder
while [ "$above" != / ]; do
  [ ! -e "$above/.git" ] || fail "the folder is inside a repository: take another one"
  above=$(dirname "$above")
done

# The number of our own server, or nothing. After a restart of the Mac another program can have the old number.
running() {
  [ -f "$folder/pid" ] || return 0
  pid=$(cat "$folder/pid")
  case "$(ps -p "$pid" -o command= 2>/dev/null)" in "$folder/stalwart "*) echo "$pid" ;; esac
}

stop() {
  pid=$(running)
  [ -n "$pid" ] || return 0
  kill "$pid"
  for _ in $(seq 60); do
    [ -n "$(running)" ] || { rm -f "$folder/pid"; return 0; }
    sleep 0.5
  done
  fail "process $pid does not end"
}

# Right only when the server is seen to listen, and on this Mac only.
here_only() {
  pid=$(running)
  # Without a process id lsof would show the ports of every program.
  open=$(lsof -nP -a -p "${pid:-0}" -iTCP -sTCP:LISTEN -Fn | sed -n 's/^n//p')
  # The reason comes first: a server that does not end is still open.
  [ -n "$open" ] || { say "no port of the server was found"; stop; fail "it was stopped"; }
  ! echo "$open" | grep -qvE '^(127\.0\.0\.1|\[::1\]):' ||
    { say "the server listens on more than this Mac"; stop; fail "it was stopped"; }
}

# boot: an empty server waits for its settings. recovery: it takes the mailbox. run: the mail server.
launch() {
  nohup sandbox-exec -D FOLDER="$folder" -p '(version 1) (allow default)
    (deny network*) (allow network-bind network-inbound (local ip "localhost:*"))
    (allow network-outbound (remote ip "localhost:*"))
    (deny file-write*) (allow file-write* (subpath (param "FOLDER")) (literal "/dev/null"))' \
    "$folder/stalwart" --config "$folder/config.json" >>"$folder/server.log" 2>&1 </dev/null &
  echo $! >"$folder/pid"
}

case "$1" in
stop)
  stop
  say "stopped"
  exit
  ;;
start) ;;
*) fail "usage: old-server.sh start|stop <folder>" ;;
esac

if [ ! -f "$folder/stalwart" ]; then
  fail "the program is not there. Get version $version, the file stalwart-aarch64-apple-darwin.tar.gz (a Mac with an Intel
chip: stalwart-x86_64-apple-darwin.tar.gz), from
https://github.com/stalwartlabs/stalwart/releases/tag/v$version
and unpack it, so that the program is $folder/stalwart"
fi
chmod u+x "$folder/stalwart"
found=$("$folder/stalwart" --version 2>&1) || true
case "$found" in *"$version"*) ;; *) fail "the program is not version $version" ;; esac
[ -z "$(running)" ] || { here_only; say "it runs already"; cat "$folder/values.env"; exit; }

# Without the last file of a setup nothing of a half-made server is kept.
if [ ! -f "$folder/values.env" ]; then
  rm -rf "$folder/db" "$folder/tls" "$folder/config.json" "$folder/server.log"
  mkdir "$folder/tls"
  cd "$folder/tls"
  # The authority signs one certificate, then its key is gone: it can never vouch for another server.
  printf '%s\n' '[req]' 'distinguished_name=d' '[d]' '[ca]' \
    'basicConstraints=critical,CA:TRUE' 'keyUsage=critical,keyCertSign' 'subjectKeyIdentifier=hash' '[leaf]' \
    'basicConstraints=critical,CA:FALSE' 'subjectAltName=DNS:localhost' 'keyUsage=critical,digitalSignature' \
    'extendedKeyUsage=serverAuth' 'authorityKeyIdentifier=keyid' >openssl.cnf
  /usr/bin/openssl req -x509 -newkey rsa:2048 -nodes -days 365 -subj "/CN=Test authority" -config openssl.cnf \
    -extensions ca -keyout ca.key -out ca.pem 2>/dev/null
  /usr/bin/openssl req -newkey rsa:2048 -nodes -subj /CN=localhost -config openssl.cnf -keyout leaf.key \
    -out leaf.csr 2>/dev/null
  /usr/bin/openssl x509 -req -in leaf.csr -CA ca.pem -CAkey ca.key -CAcreateserial -days 365 -extfile openssl.cnf \
    -extensions leaf -out leaf.pem 2>/dev/null
  /usr/bin/openssl pkcs8 -topk8 -nocrypt -in leaf.key -out leaf8.key
  rm -f ca.key leaf.key leaf.csr ca.srl openssl.cnf
fi
cd "$folder"

free() { python3 -c 'import socket, sys
for port in range(int(sys.argv[1]), int(sys.argv[1]) + 100):
    try: socket.socket().bind(("127.0.0.1", port))
    except OSError: continue
    print(port); break' "$1"; }

if [ ! -f values.env ]; then
  STALWART_RECOVERY_MODE_PORT=$(free 18080)
  STALWART_RECOVERY_ADMIN=setup:$(/usr/bin/openssl rand -hex 24)
  export STALWART_RECOVERY_MODE_PORT STALWART_RECOVERY_ADMIN STALWART_RECOVERY_MODE_BIND=127.0.0.1
  trap stop EXIT
  for step in boot recovery; do
    [ $step = boot ] || export STALWART_RECOVERY_MODE=1
    launch
    IMAP_PORT=$(free 19993) python3 - "$folder" $step <<'PY' || fail "the setup did not work: see server.log in the folder"
import base64, json, os, pathlib, secrets, shlex, sys, time, urllib.request

folder, step = pathlib.Path(sys.argv[1]), sys.argv[2]
sign_in = base64.b64encode(os.environ["STALWART_RECOVERY_ADMIN"].encode()).decode()


def call(method, **args):
    body = {"using": ["urn:ietf:params:jmap:core", "urn:stalwart:jmap"], "methodCalls": [[method, args, "a"]]}
    request = urllib.request.Request(f"http://127.0.0.1:{os.environ['STALWART_RECOVERY_MODE_PORT']}/jmap/",
                                     json.dumps(body).encode(),
                                     {"Content-Type": "application/json", "Authorization": f"Basic {sign_in}"})
    # No proxy of this Mac: the request holds a password.
    direct = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    for wait in range(60):
        try:
            answer = json.load(direct.open(request, timeout=30))
            break
        except ConnectionError:
            time.sleep(0.5)
        except urllib.error.URLError as error:
            if not isinstance(error.reason, ConnectionError):
                raise
            time.sleep(0.5)
    else:
        sys.exit("old-server: the server does not answer")
    [[name, found, _]] = answer["methodResponses"]
    if name != method or found.get("notCreated") or found.get("notUpdated"):
        sys.exit(f"old-server: {method} was refused: {json.dumps(found)[:500]}")
    return found


if step == "boot":
    call("x:Bootstrap/set", update={"singleton": {
        "defaultHostname": "localhost.example.com", "defaultDomain": "old.example.com", "requestTlsCertificate": False,
        "generateDkimKeys": False, "dataStore": {"@type": "RocksDb", "path": str(folder / "db")},
        "tracer": {"@type": "Stdout", "enable": True, "level": "info"}}})
else:
    port, password = int(os.environ["IMAP_PORT"]), secrets.token_urlsafe(24)
    tls = {name: (folder / "tls" / name).read_text() for name in ("leaf.pem", "ca.pem", "leaf8.key")}
    call("x:Certificate/set", create={"c": {"certificate": {"@type": "Text", "value": tls["leaf.pem"] + tls["ca.pem"]},
                                            "privateKey": {"@type": "Text", "secret": tls["leaf8.key"]}}})
    call("x:NetworkListener/set", create={"i": {"name": "imaps", "bind": {f"127.0.0.1:{port}": True},
                                                "protocol": "imap", "useTls": True, "implicitTls": True}})
    # The limit of 2,000 requests a minute is for a server with strangers. count.py puts mail in faster than that.
    call("x:Imap/set", update={"singleton": {"rateLimit": None}})
    [domain] = call("x:Domain/get", ids=None)["list"]
    call("x:Account/set", create={"u": {"@type": "User", "name": "test", "domainId": domain["id"],
                                        "credentials": {"0": {"@type": "Password", "secret": password}}}})
    lines = {"HOST": "localhost", "PORT": port, "ACCOUNT": "test@old.example.com", "PASSWORD": password,
             "CA_FILE": folder / "tls" / "ca.pem"}
    (folder / "values.new").write_text("".join(f"LIVE_IMAP_{k}={shlex.quote(str(v))}\n" for k, v in lines.items()))
PY
    stop
  done
  trap - EXIT
  unset STALWART_RECOVERY_MODE STALWART_RECOVERY_ADMIN STALWART_RECOVERY_MODE_PORT STALWART_RECOVERY_MODE_BIND
  mv values.new values.env
fi

launch
# Right only when the mailbox opens with the certificate and the password.
python3 - "$folder/values.env" <<'PY' || { stop; fail "the server does not answer: see server.log in the folder"; }
import imaplib, shlex, ssl, sys, time

values = dict(shlex.split(line)[0].split("=", 1) for line in open(sys.argv[1]))
context = ssl.create_default_context(cafile=values["LIVE_IMAP_CA_FILE"])
for wait in range(60):
    try:
        server = imaplib.IMAP4_SSL("localhost", int(values["LIVE_IMAP_PORT"]), ssl_context=context, timeout=30)
        break
    except ConnectionError:
        time.sleep(0.5)
else:
    sys.exit(1)
server.login(values["LIVE_IMAP_ACCOUNT"], values["LIVE_IMAP_PASSWORD"])
server.logout()
PY
here_only
say "Stalwart $version runs on this Mac only, process $(cat pid). These lines belong into the values file:"
cat values.env
