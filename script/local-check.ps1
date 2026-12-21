[CmdletBinding()]
param()
$ErrorActionPreference = 'Stop'
$manifest = Get-Content -LiteralPath "$PSScriptRoot/../crates/zed/Cargo.toml" -Raw
if ($manifest -notmatch '(?m)^version\s*=\s*"(\d+\.\d+\.\d+)"') {
    throw 'Cannot identify the Zed version in crates/zed/Cargo.toml.'
}
$current = [version]$Matches[1]
$release = Invoke-RestMethod -Uri 'https://api.github.com/repos/zed-industries/zed/releases/latest' -TimeoutSec 30
if ($release.draft -or $release.prerelease -or $release.tag_name -notmatch '^v(\d+\.\d+\.\d+)$') {
    throw 'Unexpected upstream release metadata.'
}
$latest = [version]$Matches[1]
[pscustomobject]@{
    LocalBase = $current.ToString()
    LatestStable = $latest.ToString()
    UpdateAvailable = $latest -gt $current
    Notes = "https://github.com/zed-industries/zed/releases/tag/v$latest"
}
