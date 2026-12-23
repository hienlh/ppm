# PPM

PPM (Project & Process Manager) is a web IDE and project manager that runs on your own machine and opens in a browser,
on a desktop or a phone. It puts AI chat, a terminal, git, a code editor, a database viewer and a file explorer in one
tab. Chats run on Claude through the Claude Agent SDK, and on Codex.

This is the Rust build, 0.28 and later. It replaces the TypeScript build (0.27 and earlier), keeps the `ppm` command
and the same npm package, and reads your 0.27 data the first time it starts.

## Install

You need [Bun](https://bun.sh) on your `PATH`: 1.3.11 or newer, 1.4.4 or newer on Windows. Claude chats run in a Bun
process that hosts the Claude Agent SDK, and extensions, DOCX previews, chat drafts and voice replies run under it
too: without Bun, chats do not work at all, and PPM refuses to use a Bun older than that. The install scripts check
for it and stop with the command to install Bun when it is missing or too old; they never install it for you.

| Machine | 0.28 |
|---|---|
| macOS, Apple silicon (arm64) | Supported. macOS 11 or newer. |
| macOS, Intel (x64) | Supported. macOS 11 or newer. |
| Linux x64 | Supported. glibc 2.17 or newer. |
| Windows x64 | Supported from 0.28.0. |
| Linux arm64 | **Not in 0.28 yet.** The scripts install 0.27.4, which keeps working. Whether to build it is not decided. |

macOS and Linux:

```sh
curl -fsSL https://ppm.sh/install | sh
```

Windows (PowerShell):

```powershell
irm https://ppm.sh/install.ps1 | iex
```

Each script asks the npm registry for the newest stable version, checks that it has a build for your machine, and runs
`bun add -g @hienlh/ppm@<version>`. It does not edit your `PATH` or install Bun. If `ppm` is not found afterwards it
prints the folder to add.

Or install it yourself, with either package manager:

```sh
bun add -g @hienlh/ppm
npm install -g @hienlh/ppm
```

**On Linux arm64, never install `@hienlh/ppm` without a version.** It would pick 0.28, which has no binary there. Use
`@hienlh/ppm@0.27.4`, or let the install script do it. If it happens anyway, `ppm start` installs 0.27.4 by itself on a
machine that already ran 0.27 (your data is not touched), and on a new machine prints the command to install 0.27.4
and stops. See docs/upgrade-from-0.27.md, "No 0.28 build for this machine".

The scripts read these environment variables, and `--dry-run` (`-DryRun` on Windows) prints what they would run and
changes nothing:

| Variable | Meaning |
|---|---|
| `PPM_CHANNEL` | `stable` (default) or `beta`. See [Channels](#channels). |
| `PPM_VERSION` | An exact version, for example `0.27.4`. Wins over `PPM_CHANNEL`. |
| `PPM_INSTALLER` | `bun` (default) or `npm`. |

### First start

```sh
ppm init        # port (default 3210), password, folder to scan for projects
ppm start       # starts the server in the background
ppm open        # opens it in your browser
```

`ppm init -y` takes the defaults; `--port`, `--scan`, `--password` and `--auth`/`--no-auth` answer the questions on the
command line. More commands you will use:

```sh
ppm status              # is it running, on which port
ppm logs -f             # follow the log
ppm restart             # restart the server
ppm stop                # stop the server; ppm down also stops the supervisor and the tunnel
ppm autostart enable    # start PPM when you sign in (disable, status)
ppm --help              # everything else
```

PPM keeps its data in `~/.ppm` (or the folder `PPM_HOME` names). The database is `ppm-rs.db`.

## Upgrading from 0.27

0.28 reads the data of 0.27.0 and later, and of 0.26.52. Anything older stops with a message asking you to update
first. Nothing is changed in that case.

1. **If you are on 0.27.2 or older, go to 0.27.4 first.** Press Upgrade in the app, or run
   `bun add -g @hienlh/ppm@0.27.4` (or `npm install -g @hienlh/ppm@0.27.4`), and restart. On 0.27.0 to 0.27.2 an upgrade
   straight to 0.28 can install the new build beside the running one and then restart into the old one. The install
   scripts refuse to go from those versions straight to 0.28 and tell you to do this first.
2. Stop PPM with `ppm down`.
3. Install 0.28: run the install script above, or `bun add -g @hienlh/ppm`. If you installed 0.27 with its binary
   script (`~/.ppm/bin/ppm`), take `~/.ppm/bin` out of your `PATH` first: it would still win over the new `ppm`.
4. Run `ppm start`. The first start moves your data. It copies `ppm.db` to a private folder, builds `ppm-rs.db`
   from the copy, checks it, and then renames the 0.27 files to `ppm.db.bak-v<schema>-<date>` (`vault-files` becomes
   `vault-files.bak-v<schema>-<date>`). 0.27's own database is never opened or changed. Only `ppm start` does this: any
   other command in an unconverted folder says "run `ppm start` to move your 0.27 data" and changes nothing.

Projects, chats, accounts, settings, the vault and tunnels come with you. Details, and the list of every file, are in
[docs/upgrade-from-0.27.md](docs/upgrade-from-0.27.md).

## Going back to 0.27.4

The backups from step 4 are the way back. You get 0.27's data as it was at the upgrade; what you did in 0.28 since then
stays in `ppm-rs.db` and is not in it. Claude sign-ins that 0.28 refreshed need signing in again.

```sh
ppm stop                          # PPM 0.28; ppm autostart disable first if it starts at login
cd ~/.ppm
mv ppm-rs.db ppm-rs.db.after-0.28
mv vault-files vault-files.after-0.28
mv vault-files.bak-v90-20261222 vault-files
mv ppm.db.bak-v90-20261222 ppm.db
mv ppm.db.bak-v90-20261222-wal ppm.db-wal      # if it exists
mv ppm.db.bak-v90-20261222-shm ppm.db-shm      # if it exists
bun add -g @hienlh/ppm@0.27.4
ppm start
```

Use the names you actually have (`ls ~/.ppm`): `v90` is the schema and `20261222` the day of the upgrade. Rename all
three database files back; the `-wal` file can hold 0.27's last changes.

**Then do not press Upgrade.** While 0.28.0 is the newest stable version, 0.27.4 offers it again on any machine that can
install it. Pressing Upgrade takes you to 0.28 again and imports 0.27's current data a second time; what you did in 0.28
before stays in `ppm-rs.db.after-0.28`. Nothing installs unless you press Upgrade or run `ppm upgrade`.

## Channels

| Channel | Follows | For |
|---|---|---|
| `stable` (default) | npm dist-tag `latest`: `0.28.0`, `0.28.1`, … | Everyone |
| `beta` | npm dist-tag `next`: `0.28.1-beta.1`, … | New features, a few days before they reach stable |

A stable machine is never offered a prerelease. Switch with Settings → General, or:

```sh
ppm config set update_channel beta      # or: stable
ppm upgrade --check                     # look for an update without installing it
ppm upgrade                             # install it
```

A machine installed with `bun add -g` or `npm install -g` upgrades itself with the same package manager.

## More

- [CHANGELOG.md](CHANGELOG.md): what changed in each version.
- [docs/upgrade-from-0.27.md](docs/upgrade-from-0.27.md): the move from 0.27 and the way back, step by step.
- [docs/release-ci.md](docs/release-ci.md): how a release is built and published.

PPM is released under the [Elastic License 2.0](LICENSE). Third-party notices are in
[THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md).
