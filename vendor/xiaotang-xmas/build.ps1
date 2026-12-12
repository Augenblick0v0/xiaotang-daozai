# Build with the C# compiler that ships with Windows (.NET Framework 4.x). No SDK needed.
# Usage:  powershell -ExecutionPolicy Bypass -File build.ps1
param([string]$OutputPath)
$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot
$csc = Join-Path $env:WINDIR 'Microsoft.NET\Framework64\v4.0.30319\csc.exe'
if (-not (Test-Path $csc)) { $csc = Join-Path $env:WINDIR 'Microsoft.NET\Framework\v4.0.30319\csc.exe' }
# Output name: 圣诞桌面.exe (written as char codes so this script stays ASCII-safe)
$name = (-join [char[]](0x5723, 0x8BDE, 0x684C, 0x9762)) + '.exe'
if ($OutputPath) { $name = $OutputPath }
$sources = Get-ChildItem -Path . -Filter *.cs | ForEach-Object { $_.Name }
& $csc /nologo /codepage:65001 /target:winexe /optimize+ /unsafe /win32manifest:app.manifest /win32icon:assets/ChristmasDesktop.ico `
    /r:System.Windows.Forms.dll /r:System.Drawing.dll /r:Accessibility.dll /r:System.Net.Http.dll /r:System.Runtime.Serialization.dll `
    /resource:assets/ChristmasFir.png,ChristmasFir.png /resource:assets/Snowplow.png,Snowplow.png /resource:assets/SnowplowWheel.png,SnowplowWheel.png `
    /resource:LICENSE,LICENSE /resource:NOTICE,NOTICE "/out:$name" @sources
if ($LASTEXITCODE -ne 0) { throw "Build failed" }
Write-Host "OK -> $name"
