#!/bin/bash
# Proves that a new person can start a first session in Composer mode, with each
# agent an admin can tick. For every agent: start the workspace image the way the
# docker backend does, wait for the agent to install, then ask for a session the
# way the New session form does. Any refusal fails the test.
#
#   deploy/aoe-image/first-session-test.sh <workspace-image>
#
# Needs docker, curl, and a network: agents install from their registries, and
# the test project is cloned from GitHub. No agent key is used, so this covers
# starting a session, not an agent's reply.
set -euo pipefail

IMAGE=${1:?usage: first-session-test.sh <workspace-image>}
AGENTS="claude codex gemini opencode"
INSTALL_TIMEOUT=300
PREFIX="first-session-$$"
WORK=$(mktemp -d)

cleanup() {
    for agent in $AGENTS; do
        docker rm -f -v "$PREFIX-$agent" >/dev/null 2>&1 || true
    done
    rm -rf "$WORK"
}
trap cleanup EXIT

check() {
    local agent=$1 name="$PREFIX-$1" app=/home/aoe/.config/agent-of-empires
    local bundle port token url status deadline

    bundle="schema_version = 1
[settings.session]
default_tool = \"$agent\"
[[projects]]
name = \"hello-world\"
remote = \"https://github.com/octocat/Hello-World.git\""

    # The bundle is served inside the container, standing in for CityHall, so the
    # test needs no route from the container back to the host.
    docker run -d --name "$name" -p 127.0.0.1:0:8080 -v /home/aoe \
        -e "CITYHALL_AGENTS=$agent" \
        -e "TEST_BUNDLE=$bundle" \
        -e AOE_CITYHALL_BUNDLE_URL=http://127.0.0.1:8190/bundle.toml \
        -e AOE_CITYHALL_BUNDLE_TOKEN=test \
        "$IMAGE" sh -c '
            mkdir -p /tmp/bundle && printf "%s\n" "$TEST_BUNDLE" >/tmp/bundle/bundle.toml
            python3 -m http.server 8190 --bind 127.0.0.1 --directory /tmp/bundle >/dev/null 2>&1 &
            until curl -fsS -o /dev/null http://127.0.0.1:8190/bundle.toml 2>/dev/null; do sleep 0.2; done
            exec "$@"' sh \
        aoe serve --host 0.0.0.0 --port 8080 --auth token --behind-proxy \
        --allowed-host 127.0.0.1 --cityhall \
        --dangerously-allow-plaintext-remote --foreground >/dev/null

    deadline=$((SECONDS + INSTALL_TIMEOUT))
    until docker exec "$name" grep -qx "installed $agent" "$app/cityhall-agents/provision.log" 2>/dev/null; do
        if [ "$SECONDS" -ge "$deadline" ]; then
            echo "$agent: not installed after ${INSTALL_TIMEOUT}s"
            docker exec "$name" cat "$app/cityhall-agents/provision.log" || docker logs "$name"
            return 1
        fi
        sleep 2
    done

    port=$(docker port "$name" 8080/tcp | head -1)
    token=$(docker exec "$name" cat "$app/serve.token")
    url="http://127.0.0.1:${port##*:}/api/sessions"
    status=$(curl -sS --retry 10 --retry-connrefused --max-time 60 -o "$WORK/$agent.json" -w '%{http_code}' \
        -H "Authorization: Bearer $token" -H 'Content-Type: application/json' \
        -d "{\"path\":\"\",\"tool\":\"$agent\",\"worktree_enabled\":true,\"create_new_branch\":true,\"view\":\"structured\"}" \
        "$url")
    case "$status" in
    2??) echo "$agent: session created" ;;
    *)
        echo "$agent: session refused with $status: $(cat "$WORK/$agent.json")"
        return 1
        ;;
    esac
}

pids=()
for agent in $AGENTS; do
    check "$agent" &
    pids+=($!)
done
failed=0
for pid in "${pids[@]}"; do
    wait "$pid" || failed=1
done
exit "$failed"
