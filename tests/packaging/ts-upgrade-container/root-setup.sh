#!/bin/bash
# Root, inside the container (ts-upgrade-container.sh): registry.npmjs.org on loopback, the fake registry on 18741 and
# the HTTPS peer that answers 0.27's dist-tags check on 443, each a system service of the container. No network leaves
# the container (--network=none), so `npm`, `bun` and 0.27's update check reach only these two.
set -eu
grep -q registry.npmjs.org /etc/hosts || echo "127.0.0.1 registry.npmjs.org" >>/etc/hosts
cp /t11/dist-tags.json /run/dist-tags.json
systemd-run -q --unit=fake-registry -E FAKE_REGISTRY_DIST_TAGS=/t11/registry-tags.json \
  /opt/bun /t11/fake-npm-registry.mjs /reg 18741
systemd-run -q --unit=fake-peer -E DIST_TAGS_FILE=/run/dist-tags.json -E ASKED_LOG=/run/asked.log \
  /opt/bun /t11/npm-dist-tags-peer.mjs 18742 443 /t11/peer.pem /t11/peer.key
for _ in $(seq 180); do
  /opt/node/bin/node -e 'fetch("http://127.0.0.1:18741/@hienlh%2fppm").then(r=>process.exit(r.ok?0:1),()=>process.exit(1))' && exit 0
  sleep 1
done
echo "the fake registry did not answer" >&2
exit 1
