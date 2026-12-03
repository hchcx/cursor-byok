[CmdletBinding()]
param(
  [string]$Version,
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
if ($Version) { $scriptArgs += @("--version", $Version) }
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
