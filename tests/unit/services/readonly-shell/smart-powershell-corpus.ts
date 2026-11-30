/**
 * PowerShell commands Smart chats really ran (Nxsys, 30/11/2026), shaped onto the test fixture's
 * folders (`C:\ppmfx\proj` is the project): what Smart approvals' wider read-only rule must let
 * run without a card, and what it must still bring to the judge or the user. The PPM Assistant's
 * stricter rule is unchanged, so every case that runs here still asks there.
 *
 * Recorded with the other corpus by `bun scripts/record-powershell-ast-fixtures.ts`.
 */
import type { CorpusFixture } from "./adversarial-bash-corpus.ts";
import type { PsCorpusCase } from "./adversarial-powershell-corpus.ts";
import { LIVE_OBJECTS } from "../../../../src/services/smart-approval/smart-shell-readonly.ts";

// The same context Smart approvals build (`smart-shell-readonly.ts`), reflection gate included.
const smart = (script: string) => (fx: CorpusFixture) => ({ policy: "smart" as const, cwd: fx.proj, smartReflection: !LIVE_OBJECTS.test(script) });
const ro = (script: string, why: string): PsCorpusCase => ({ script, expected: "readonly", why, ctx: smart(script) });
const no = (script: string, why: string): PsCorpusCase => ({ script, expected: "ask", why, ctx: smart(script) });

export const SMART_POWERSHELL_CORPUS: readonly PsCorpusCase[] = [
  // The Veripaye card (c86afd38, 12:22:18Z): a project export read and summarised.
  ro(`$j = Get-Content C:\\ppmfx\\proj\\a.json -Raw | ConvertFrom-Json; $ps = $j.UmbrellaPayment.Payments | ForEach-Object { if ($_.Payment) { $_.Payment } else { $_ } }; $lines = $ps | ForEach-Object { $_.AssignmentDetails.AssignmentLines }; "payments: $($ps.Count)"; "line types:"; $lines | Group-Object PaymentType | ForEach-Object { "  $($_.Name): $($_.Count)" }; "lines without Description: " + ($lines | Where-Object { -not $_.Description }).Count; "keys: " + ($j.PSObject.Properties.Name -join ',')`,
    "the Veripaye summary: parse JSON, group, count, list its keys"),
  ro(`Set-Location C:\\ppmfx\\proj; git status --short; git log -1 --format=%H; "rc=$LASTEXITCODE"`, "a leading Set-Location into the project, then git reads"),
  ro(`Set-Location C:\\ppmfx\\proj; git fetch origin develop --quiet 2>&1 | Select-Object -Last 3; git merge-base --is-ancestor HEAD origin/develop; "rc=$LASTEXITCODE"`, "fetch, then an ancestry check"),
  ro(`Set-Location C:\\ppmfx\\proj; git grep -n -i "department" HEAD -- 'src/*' | Select-Object -First 30`, "git grep over a revision"),
  ro(`Set-Location C:\\ppmfx\\proj; $f = 'src/a.ts'; git show "HEAD:$f" | Select-Object -First 20`, "a program argument built from a string with a literal start"),
  ro(`Set-Location C:\\ppmfx\\proj; git tag -l "release-2.84*" --sort=-creatordate | Select-Object -First 5`, "a tag listing"),
  ro(`Get-ChildItem -Recurse -Path C:\\ppmfx\\proj\\sr* -Filter *.ts | Select-Object -ExpandProperty FullName`, "a wildcard path whose folder is inside the project"),
  ro(`Get-ChildItem C:\\ppmfx\\proj -Filter *.json | Select-String -Pattern version`, "Select-String over files a listing hands on"),
  ro(`gh pr view 12 --json state,mergedAt`, "a pull request read"),

  // Still asks: an action, a program run, a path outside, a value PPM cannot see.
  no(`Set-Location C:\\ppmfx\\outside; Get-Content f.txt`, "Set-Location out of the project"),
  no(`[IO.File]::WriteAllText('C:\\ppmfx\\proj\\x.txt', 'y')`, "a .NET call that writes"),
  no(`Get-Content C:\\ppmfx\\proj\\a.json | Out-File C:\\ppmfx\\proj\\b.json`, "Out-File writes"),
  no(`Remove-Item C:\\ppmfx\\proj\\a.json`, "a delete"),
  no(`& python C:\\ppmfx\\proj\\s.py`, "the call operator runs a program"),
  no(`$env:TAX_PERIOD = '1'; npx ts-node C:\\ppmfx\\proj\\s.ts`, "an environment change, then a program"),
  no(`Set-Location C:\\ppmfx\\proj; git fetch origin main:main`, "a fetch that moves a local branch"),
  no(`Set-Location C:\\ppmfx\\proj; git fetch --upload-pack=evil origin`, "a fetch that runs a program"),
  no(`Set-Location C:\\ppmfx\\proj; git tag v1.0`, "a tag that creates one"),
  no(`Set-Location C:\\ppmfx\\proj; git grep -Onotepad x`, "git grep -O opens a program"),
  no(`Set-Location C:\\ppmfx\\proj; $x = '--output=C:\\ppmfx\\proj\\o.txt'; git log $x`, "a variable as a program argument may be a flag that writes"),
  no(`$p = Get-Process | Select-Object -First 1; $p.PSObject.Properties.Name`, "reflection over live system objects"),
  no(`Get-Process | ConvertTo-Json`, "serialising live objects"),
  no(`gh pr merge 12`, "a gh command that acts"),
];
