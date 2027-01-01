#!/bin/sh
# Starts the real agents in the real sandbox. An update of an agent or of the system can break the way to its model.
#
#     tests/agents.sh SHIPRU
#
# Claude Code and Codex get a sign-in that is made up, and must get as far as being told so by their model's own
# server. Pi and Codex get a stand-in for a model, and must bring an issue to a reviewed change. So the commands that an
# agent runs must work in the sandbox, whatever sandbox the agent has of its own.
set -eu
shipru=$(realpath "$1")
here=$(realpath "$(dirname "$0")")
work=$(mktemp -d)
model=
trap 'kill $model 2> /dev/null || true; rm -rf "$work"' EXIT
cp "$here"/../agents/*.json "$work"
(cd "$work" && npm ci --loglevel error --no-audit --no-fund --ignore-scripts)
mkdir -p "$work/home/.codex" "$work/code"
echo '{"auth_mode":"apikey","OPENAI_API_KEY":"made-up"}' > "$work/home/.codex/auth.json"
git -C "$work/code" init -q
git -C "$work/code" -c user.name=test -c user.email=test@example.com commit -q --allow-empty -m start
printf 'Say hello\n\n## Acceptance\n\nThere is a file.\n' > "$work/issue.md"
mkfifo "$work/port"
python3 "$here/model.py" "$work/calls" > "$work/port" &
model=$!
read -r port < "$work/port"

failed=0
config=
# An agent, what must be in the log, and what else its settings say.
try() {
    cat > "$work/$1.toml" << END
folder = "$work/$1"
trace_store = ["sh", "-c", 'cd "\$0" && mkdir -p "\$(dirname "\$1")" && cat > "\$1"', "$work/$1/try"]
[[repo]]
name = "o/r"
check = "true"
[agents.$1]
family = "its own"
$3
[roles]
write = ["$1"]
review = ["$1"]
review_by = "any"
[limits]
write_minutes = 1
END
    attempt "$1" "$2" "$work/code"
}
# With the settings in a file of that name.
attempt() {
    : > "$work/calls"
    HOME=$work/home CODEX_CONFIG=$config ANTHROPIC_API_KEY=made-up ROUTER_KEY=made-up-for-the-router PATH=$work/node_modules/.bin:$PATH \
        "$shipru" --config "$work/$1.toml" try "$work/issue.md" --code "$3" > "$work/said" 2>&1 || true
    if grep -q "$2" "$work/said"; then
        echo "$1: works"
    else
        echo "$1: does not work"
        cat "$work/said"
        failed=1
    fi
}
# Every request must carry its own step's saved parent and job, including retries.
check_traces() {
    python3 - "$work" "$1" <<'PYTHON'
import gzip
import json
from pathlib import Path
import sys

work = Path(sys.argv[1])
expected = set()
for path in (work / sys.argv[2] / "try").glob("date=*/*.jsonl.gz"):
    with gzip.open(path) as lines:
        spans = [json.loads(line)["resourceSpans"][0]["scopeSpans"][0]["spans"][0] for line in lines]
    if any(path.name != f"{span['traceId']}.jsonl.gz" for span in spans):
        sys.exit("span and trace filename disagree")
    root = spans[0]
    attrs = {a["key"]: a["value"].get("stringValue") for a in root["attributes"]}
    expected.add((f"00-{root['traceId']}-{root['spanId']}-01", f"{attrs['shipru.role']} {attrs['shipru.item']}"))
seen = {tuple(json.loads(line)) for line in (work / "calls").read_text().splitlines()}
if {job.split()[0] for _, job in expected} != {"writer", "reviewer"} or seen != expected:
    sys.exit("provider headers do not match the saved writer and reviewer traces")
PYTHON
}

try claude '"fault":"Ours(Credential)"' ''
try codex '"fault":"Ours(Credential)"' ''
config="{\"model_provider\":\"it\",\"model_providers\":{\"it\":{\"name\":\"it\",\"base_url\":\"http://127.0.0.1:$port/v1\",\"wire_api\":\"responses\",\"http_headers\":{\"krepis-call-site\":\"{job}\"}}}}"
try codex '^The change is on the branch' "env = ['CODEX_CONFIG']
hosts = ['127.0.0.1:$port']"
check_traces codex
try pi '^The change is on the branch' "model = 'stand-in'
[router]
url = 'http://127.0.0.1:$port/v1'
key_env = 'ROUTER_KEY'
headers = { krepis-call-site = '\$SHIPRU_JOB' }"
check_traces pi
try pi '"fault":"Ours(Unpaid)"' "model = 'unpaid'
[router]
url = 'http://127.0.0.1:$port/v1'
key_env = 'ROUTER_KEY'"

# Claude's review must end with a verdict, not with a plan that waits for a person.
cat > "$work/claude-review.toml" << END
folder = "$work/claude-review"
[[repo]]
name = "o/r"
check = "true"
[router]
url = 'http://127.0.0.1:$port/v1'
key_env = 'ROUTER_KEY'
[agents.pi]
family = "one"
model = "stand-in"
[agents.claude]
family = "another"
env = ['ANTHROPIC_BASE_URL']
hosts = ['127.0.0.1:$port']
[roles]
write = ["pi"]
review = ["claude"]
[limits]
write_minutes = 1
review_minutes = 1
END
export ANTHROPIC_BASE_URL="http://127.0.0.1:$port"
attempt claude-review '^The change is on the branch' "$work/code"
unset ANTHROPIC_BASE_URL

# Somebody's first minutes: the settings that `shipru init` writes must do, here for a project with a package.
mkdir "$work/new"
cd "$work/new"
git init -q
git remote add origin https://github.com/o/r
echo '{"scripts": {"test": "node -e \"require('"'is-odd'"')\""}, "dependencies": {"is-odd": "3.0.1"}}' > package.json
echo node_modules > .gitignore
npm install --package-lock-only --loglevel error --no-audit --no-fund
git add .
git -c user.name=test -c user.email=test@example.com commit -qm start
HOME=$work/home PATH=$work/node_modules/.bin:$PATH "$shipru" --config "$work/new.toml" init > /dev/null
# Only the stand-in answers here, and it speaks as Codex.
sed "/^\[agents.claude\]/,/^family/d; s/, \"claude\"//; s/^review = .*/&\nreview_by = \"any\"/
    s/^\[agents.codex\]/&\nenv = ['CODEX_CONFIG']\nhosts = ['127.0.0.1:$port']/" "$work/new.toml" > "$work/first minutes.toml"
attempt "first minutes" '^The change is on the branch' "$work/new"
exit $failed
