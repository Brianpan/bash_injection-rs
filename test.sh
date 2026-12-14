#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")"
make
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
run() {
    AGENT_UUID=test-agent-123 AGENT_LOG="$tmp/$1" LD_PRELOAD="$PWD/libbash_injection.so" bash --norc -c "$2"
}
run main 'echo builtin >/dev/null; false; enable -n echo false; echo hello; sleep 0.2; false; ls /tmp >/dev/null'
run parallel 'for i in {1..20}; do /bin/echo "$i" >/dev/null & done; wait'
env -u AGENT_UUID AGENT_LOG="$tmp/default" LD_PRELOAD="$PWD/libbash_injection.so" bash --norc -c '/bin/true; :'
export SAMPLE=$'a"b\\c\n☃'
run escape '/bin/echo "$SAMPLE" >/dev/null'
printf '#!/no/such/interpreter\n' > "$tmp/bad"
chmod +x "$tmp/bad"
export BAD="$tmp/bad"
run fail '"$BAD" 2>/dev/null || :'
cat > "$tmp/hooks.c" <<'C'
#define _GNU_SOURCE
#include <assert.h>
#include <sched.h>
#include <sys/wait.h>
#include <unistd.h>
static int launch(void *unused) {
    (void)unused;
    char *args[] = {"true", NULL};
    execvp("true", args);
    return 99;
}
int main(void) {
    static _Alignas(16) char stack[65536];
    int parent_tid = 0;
    int pid = clone(launch, stack + sizeof stack, SIGCHLD | CLONE_PARENT_SETTID, NULL, &parent_tid);
    assert(parent_tid == pid);
    assert(pid > 0 && wait3(NULL, 0, NULL) == pid);
    pid = vfork();
    if (!pid) {
        char *args[] = {"false", NULL};
        execv("/bin/false", args);
        _exit(99);
    }
    assert(pid > 0 && wait4(pid, NULL, 0, NULL) == pid);
    pid = fork();
    if (!pid) _exit(launch(NULL));
    siginfo_t info;
    assert(pid > 0 && !waitid(P_PID, pid, &info, WEXITED | WNOWAIT));
    assert(!waitid(P_PID, pid, &info, WEXITED));
    pid = fork();
    if (!pid) {
        char *args[] = {"sh", "-c", "kill -TERM $$", NULL};
        execv("/bin/sh", args);
        _exit(99);
    }
    assert(pid > 0 && wait(NULL) == pid);
}
C
gcc -Wall -Wextra "$tmp/hooks.c" -o "$tmp/hooks"
AGENT_UUID=test-agent-123 AGENT_LOG="$tmp/api" LD_PRELOAD="$PWD/libbash_injection.so" "$tmp/hooks"
python3 - "$tmp" <<'PY'
import json,sys,datetime,pathlib
def read(name, agent="test-agent-123"):
    rows = [json.loads(line) for line in (pathlib.Path(sys.argv[1])/name).read_text().splitlines()]
    for r in rows:
        assert set(r)==set("agent_id time_elapsed command arg timestamp status_code".split())
        assert r["agent_id"]==agent
        assert type(r["time_elapsed"]) is int and r["time_elapsed"]>=0
        datetime.datetime.strptime(r["timestamp"],"%Y-%m-%dT%H:%M:%SZ")
    return rows
rows=read("main")
assert [(r["command"],r["arg"],r["status_code"]) for r in rows]==[
    ("echo","hello",0),("sleep","0.2",0),("false","",1),("ls","/tmp",0)],rows
assert rows[1]["time_elapsed"]>=200
print("PASS external commands, builtin exclusion, JSON and statuses (sleep %d ms)" % rows[1]["time_elapsed"])
assert sorted(int(r["arg"]) for r in read("parallel"))==list(range(1,21))
assert [(r["command"],r["status_code"]) for r in read("fail")]==[("bad",2)]
assert [r["arg"] for r in read("escape")]==['a"b\\c\n☃']
print("PASS 20 concurrent children, exec failure and JSON escaping")
assert [(r["command"],r["status_code"]) for r in read("api")]==[("true",0),("false",1),("true",0),("sh",15)]
print("PASS clone, vfork, execvp, execv, wait3, wait4, waitid, wait and signal status")
assert [r["command"] for r in read("default", "unknown")]==["true"]
print("PASS default agent ID and clone parent TID")
PY
