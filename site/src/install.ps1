param(
    [Parameter(Mandatory)]
    [ValidateSet('claude', 'codex', 'cursor', 'copilot', 'other')]
    [string]$Agent
)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
if ($env:OS -ne 'Windows_NT' -or ($env:PROCESSOR_ARCHITECTURE -ne 'AMD64' -and $env:PROCESSOR_ARCHITEW6432 -ne 'AMD64')) {
    throw 'This installer requires x86-64 Windows.'
}
$folder = @{claude='.claude'; cursor='.cursor'; copilot='.copilot'; codex='.agents'; other='.agents'}[$Agent]
$bin = Join-Path $env:LOCALAPPDATA 'Programs\retina'
$exe = Join-Path $bin 'retina.exe'
$skill = Join-Path $HOME "$folder\skills\retina"
foreach ($path in @($exe, $skill)) {
    if (Test-Path -LiteralPath $path) { throw "Already exists: $path. Move it aside first." }
}
$base = '@DOWNLOAD@'
$archive = 'retina-x86_64-pc-windows-msvc.zip'
$tmp = Join-Path ([IO.Path]::GetTempPath()) ([IO.Path]::GetRandomFileName())
New-Item -ItemType Directory -Path $tmp | Out-Null
try {
    $zip = Join-Path $tmp $archive
    $checksums = Join-Path $tmp 'SHA256SUMS.txt'
    Invoke-WebRequest -UseBasicParsing "$base/SHA256SUMS.txt" -OutFile $checksums
    Invoke-WebRequest -UseBasicParsing "$base/$archive" -OutFile $zip
    $rows = @(Get-Content -LiteralPath $checksums | Where-Object { ($_ -split '\s+')[1] -eq $archive })
    if ($rows.Count -ne 1 -or ($rows[0] -split '\s+')[0] -ne (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash) {
        throw 'Missing or incorrect Retina checksum.'
    }
    Expand-Archive -LiteralPath $zip -DestinationPath $tmp -Force
    & "$tmp\retina.exe" --version
    if ($LASTEXITCODE -ne 0) { throw 'retina.exe did not run.' }
    New-Item -ItemType Directory -Force -Path $bin, $skill | Out-Null
    [IO.File]::Copy("$tmp\retina.exe", $exe)
    [IO.File]::Copy("$tmp\SKILL.md", "$skill\SKILL.md")
    Write-Output "Installed $exe and $skill\SKILL.md"
    if (($env:Path -split ';') -notcontains $bin) { Write-Output "Add $bin to your user Path." }
    Write-Output 'Restart your agent to load the skill.'
} finally {
    Remove-Item -LiteralPath $tmp -Recurse -Force
}
