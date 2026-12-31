#!/usr/bin/env bash
# Follows "In front of a game server" in the README on a clean Linux computer
# with systemd, with the commands and files that stand there, and plays through
# the result. It adds a user, files in /etc and a service, so it runs only where
# CI is set.
set -euo pipefail
cd "$(dirname "$0")/.."
[ -n "${CI:-}" ] || { echo "this changes the system, so it runs only in CI"; exit 1; }

say() { echo "== $*"; }

# The first code block of the README behind a line with this text.
block() {
  awk -v after="$1" '
    !found { if (index($0, after)) found = 1; next }
    !inside && /^ *```/ { inside = 1; match($0, /^ */); indent = RLENGTH; next }
    /^ *```/ && inside { exit }
    inside { print substr($0, indent + 1) }
  ' README.md
}

log() { sudo journalctl --unit browser-transport --output cat --no-pager; }

# Waits until the log of the service holds this text so many times.
until_log() {
  for _ in $(seq 90); do
    if [ "$(log | grep --count --fixed-strings "$1" || true)" -ge "${2:-1}" ]; then return; fi
    sleep 1
  done
  echo "never in the log: $1"
  exit 1
}

# Who has the port of the gateway. A computer in CI may run more than it says.
listeners() {
  echo "who listens on port 443:"
  sudo ss -ltnup 'sport = :443' || true
}

process() { systemctl show browser-transport --property MainPID --value; }

play() {
  DEPLOYED="$address:443" CHAIN="$1" OLD_CHAIN="${2:-}" \
    cargo test --locked --test deployment -- --ignored --nocapture
}

work=$(mktemp -d)
# One address of its own, as the README says for a port that others have too: a
# computer of the CI may have a program of its own at 127.0.0.2:443.
address=$(ip -4 route get 192.0.2.1 | sed -n 's/.* src \([0-9.]*\).*/\1/p')
[ -n "$address" ] || { echo "this computer has no address"; exit 1; }
echo_server=
finish() {
  status=$?
  if [ $status -ne 0 ]; then
    log | head -n 10 || true
    echo "..."
    log | tail -n 40 || true
    listeners
  fi
  [ -z "$echo_server" ] || kill "$echo_server" || true
  rm -rf "$work"
}
trap finish EXIT

# As certbot leaves it, but signed by itself.
live=/etc/letsencrypt/live/play.example.com
certificate() {
  bash tests/certificate.sh "$work/$1" "$address"
  sudo mkdir -p "$live" /etc/letsencrypt/renewal-hooks/deploy
  sudo install -m 600 "$work/$1/privkey.pem" "$live/privkey.pem"
  sudo install -m 644 "$work/$1/fullchain.pem" "$live/fullchain.pem"
}

say "a game server"
python3 examples/python/echo.py 5000 &
echo_server=$!

say "1. build and install"
block "1. Build the program" > "$work/install.sh"
cat "$work/install.sh"
bash -euo pipefail "$work/install.sh"

say "2. the certificate and its hook"
certificate first
hook=/etc/letsencrypt/renewal-hooks/deploy/browser-transport
block "2. Get a certificate" | sudo tee "$hook"
sudo chmod +x "$hook"
sudo "$hook"

say "3. the settings, on port 443"
block "3. Copy [examples/gateway.toml]" | sed "s/0\.0\.0\.0:8443/$address:443/; s/\[::\]:8443/[::1]:443/" | sudo tee /etc/browser-transport/gateway.toml

say "5. the check"
listeners
sudo -u browser-transport browser-transport --config /etc/browser-transport/gateway.toml --check
sudo browser-transport --config /etc/browser-transport/gateway.toml --check

say "6. the service"
listeners
sudo cp examples/browser-transport.service /etc/systemd/system/browser-transport.service
sudo systemctl daemon-reload
sudo systemctl enable --now browser-transport
until_log "listening on $address:443"
until_log "listening on [::1]:443"
first=$(process)
user=$(awk '/^Uid:/ { print $2 }' "/proc/$first/status")
[ "$user" = "$(id -u browser-transport)" ] || { echo "it runs as user $user"; exit 1; }
play "$work/first/fullchain.pem"

say "a renewal, without a restart"
certificate second
sudo "$hook"
until_log "the certificate was renewed"
play "$work/second/fullchain.pem" "$work/first/fullchain.pem"
[ "$(process)" = "$first" ] || { echo "it was restarted"; exit 1; }

say "it starts again when it ends"
sudo kill -KILL "$first"
until_log "listening on $address:443" 2
play "$work/second/fullchain.pem"

say "a clean stop"
sudo systemctl stop browser-transport
until_log "stopping"
result=$(systemctl show browser-transport --property Result --value)
[ "$result" = success ] || { echo "it ended with $result"; exit 1; }
say "all of it works"
