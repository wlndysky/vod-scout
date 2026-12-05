# Scan a release file for machine-specific strings before it is published (doc 15, §4).
# Fails (exit 1) when any pattern matches in either the ASCII or the UTF-16LE reading of the file.
#
#   ./scripts/scan-release.ps1 -Path dist/vod-scout.exe
#   ./scripts/scan-release.ps1 -Path dist/*.exe -ExtraPatterns $env:RELEASE_SCAN_IDENTITIES.Split(',')
#
# Path-like patterns are looked for only inside printable strings (a run of at least 16 printable
# characters), so machine code cannot produce a false "drive letter"; identity patterns are looked
# for in the whole file. The allow list (release-scan-allow.txt next to this script) holds strings
# that are removed from the text before scanning, one literal per line, '#' starts a comment.
# Keep entries exact and explain each one in a comment; never use wildcards there.
#
# The developer's own names never appear here: the release workflow reads them from the
# RELEASE_SCAN_IDENTITIES repository secret, so this public file stays free of personal data.

[CmdletBinding()]
param(
    [Parameter(Mandatory = $true, Position = 0)]
    [string[]]$Path,
    [string]$AllowFile = (Join-Path $PSScriptRoot 'release-scan-allow.txt'),
    [string[]]$ExtraPatterns = @()
)

$ErrorActionPreference = 'Stop'

# Path-like patterns: applied to printable strings only.
$pathPatterns = [System.Collections.Generic.List[string]]::new()
$pathPatterns.AddRange([string[]]@(
    '(?<![A-Za-z0-9])[A-Za-z]:\\',   # a drive path, not the "s:\n" inside an ordinary string
    '[\\/]Users[\\/]',          # a Windows user folder
    '[\\/]home[\\/]',           # a Unix home folder
    '\.cargo[\\/]',             # the cargo home (registry and git checkouts)
    '\.rustup[\\/]'             # the rustup toolchains
))

# Identity patterns: applied to the whole file.
$identityPatterns = [System.Collections.Generic.List[string]]::new()
$identityPatterns.Add('runneradmin')
foreach ($extra in $ExtraPatterns) { if ($extra) { $identityPatterns.Add($extra) } }

$allow = [System.Collections.Generic.List[string]]::new()
if (Test-Path -LiteralPath $AllowFile) {
    foreach ($line in Get-Content -LiteralPath $AllowFile) {
        $text = $line.Trim()
        if ($text -and -not $text.StartsWith('#')) { $allow.Add($text) }
    }
}

function Show-Hit([string]$file, [string]$reading, [string]$pattern, [string]$text, [int]$index) {
    $start = [Math]::Max(0, $index - 40)
    $context = $text.Substring($start, [Math]::Min(120, $text.Length - $start))
    $context = ($context -replace '[^\x20-\x7E]', '.')
    Write-Output ("LEAK  {0}  {1}  [{2}]  ...{3}..." -f $file, $reading, $pattern, $context)
    $script:hits++
}

$files = @(foreach ($item in $Path) { Get-Item -Path $item -ErrorAction Stop })
$script:hits = 0
foreach ($file in $files) {
    $bytes = [System.IO.File]::ReadAllBytes($file.FullName)
    $readings = [ordered]@{
        # ISO-8859-1 reads every byte as one character; Encoding.Latin1 is .NET Core only, and the
        # script must also run on Windows PowerShell 5.1.
        'ASCII'    = [System.Text.Encoding]::GetEncoding(28591).GetString($bytes)
        'UTF-16LE' = [System.Text.Encoding]::Unicode.GetString($bytes)
    }
    $before = $script:hits
    foreach ($reading in $readings.GetEnumerator()) {
        $text = $reading.Value
        foreach ($literal in $allow) { $text = $text.Replace($literal, '') }
        # Identity patterns anywhere in the file.
        foreach ($pattern in $identityPatterns) {
            foreach ($match in [regex]::Matches($text, $pattern)) { Show-Hit $file.Name $reading.Key $pattern $text $match.Index }
        }
        # Path patterns inside printable strings (at least 16 printable characters in a row).
        foreach ($run in [regex]::Matches($text, '[ -~]{16,}')) {
            foreach ($pattern in $pathPatterns) {
                foreach ($match in [regex]::Matches($run.Value, $pattern)) { Show-Hit $file.Name $reading.Key $pattern $run.Value $match.Index }
            }
        }
    }
    if ($script:hits -eq $before) { Write-Output ("ok    {0}  ({1:N1} MB)" -f $file.Name, ($file.Length / 1MB)) }
}

if ($script:hits -gt 0) {
    Write-Output ("scan failed: {0} match(es) in {1} file(s); fix the build or add an exact allow-list entry" -f $script:hits, $files.Count)
    exit 1
}
Write-Output 'scan passed'
