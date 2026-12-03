[CmdletBinding()]
param(
  [ValidateSet("1", "2")]
  [string]$Mode,
  [string]$Version,
  [string]$CommitMessage,
  [string]$Notes,
  [string]$NotesFile,
  [switch]$SkipChecks,
  [switch]$DryRun,
  [switch]$Yes,
  [switch]$Help
)

$ErrorActionPreference = "Stop"
$scriptArgs = @()
if ($Help) { $scriptArgs += "--help" }
if ($Mode) { $scriptArgs += @("--mode", $Mode) }
if ($Version) { $scriptArgs += @("--version", $Version) }
if ($CommitMessage) { $scriptArgs += @("--commit-message", $CommitMessage) }
if ($Notes) { $scriptArgs += @("--notes", $Notes) }
if ($NotesFile) { $scriptArgs += @("--notes-file", $NotesFile) }
if ($SkipChecks) { $scriptArgs += "--skip-checks" }
if ($DryRun) { $scriptArgs += "--dry-run" }
if ($Yes) { $scriptArgs += "--yes" }

Push-Location $PSScriptRoot
try {
  node .github/scripts/release.mjs @scriptArgs
  exit $LASTEXITCODE
} finally {
  Pop-Location
}
