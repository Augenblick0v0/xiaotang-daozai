param(
    [Parameter(Mandatory=$true)][string]$Archive,
    [string]$NotesFile,
    [Parameter(Mandatory=$true)][string]$OutputPath
)
$ErrorActionPreference = 'Stop'
$zip = Get-Item -LiteralPath $Archive
if ($zip.PSIsContainer -or $zip.Name -cnotmatch '^Daozai-(v(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*))-windows-x64\.zip$') {
    throw 'Expected a stable Daozai-vX.Y.Z-windows-x64.zip archive'
}
$version = $Matches[1]
if ($zip.Length -le 0 -or $zip.Length -gt 200MB) { throw 'Update archive size is out of range' }
$notes = if ($NotesFile) { [IO.File]::ReadAllText((Resolve-Path -LiteralPath $NotesFile).Path) } else { '' }
$manifest = [ordered]@{
    schema = 1
    version = $version
    size = $zip.Length
    sha256 = (Get-FileHash -LiteralPath $zip.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
    notes = $notes
} | ConvertTo-Json -Compress
$encoding = [Text.UTF8Encoding]::new($false)
if ($encoding.GetByteCount($manifest) -gt 256KB) { throw 'Update manifest is too large' }
$destination = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($OutputPath)
if ($destination -eq $zip.FullName) { throw 'OutputPath must differ from the update archive' }
[IO.File]::WriteAllText($destination, $manifest, $encoding)
