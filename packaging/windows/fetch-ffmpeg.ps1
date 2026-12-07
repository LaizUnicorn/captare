# Puts ffmpeg.exe (and its licence files) into a folder, for the Windows installers:
#
#   pwsh packaging\windows\fetch-ffmpeg.ps1 target\release
#
# Captare records the screen and runs its video tools with it. FFmpeg is a separate program
# under the GPL; FFmpeg-README.txt names the exact source and the libraries in this build.
#
# To update: take the new "essentials" zip and its SHA-256 from the releases at
# https://github.com/GyanD/codexffmpeg/releases (a version's files never change there).
param([Parameter(Mandatory)][string]$Destination)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

$version = '9.1'
$sha256 = 'b9bbbb3acece000cbeec994f856649354e52c773807841e78908374b24d658fd'
$url = "https://github.com/GyanD/codexffmpeg/releases/download/$version/ffmpeg-$version-essentials_build.zip"

$work = Join-Path ([IO.Path]::GetTempPath()) "captare-ffmpeg-$([guid]::NewGuid().ToString('N'))"
New-Item -ItemType Directory $work | Out-Null
try {
    $zip = Join-Path $work 'ffmpeg.zip'
    Invoke-WebRequest $url -OutFile $zip -MaximumRetryCount 3 -RetryIntervalSec 5
    $got = (Get-FileHash $zip -Algorithm SHA256).Hash
    if ($got -ne $sha256) { throw "wrong checksum for ${url}: $got" }
    Expand-Archive $zip (Join-Path $work 'out')
    $root = Join-Path $work "out\ffmpeg-$version-essentials_build"
    New-Item -ItemType Directory -Force $Destination | Out-Null
    Copy-Item (Join-Path $root 'bin\ffmpeg.exe') (Join-Path $Destination 'ffmpeg.exe') -Force
    Copy-Item (Join-Path $root 'LICENSE') (Join-Path $Destination 'FFmpeg-LICENSE.txt') -Force
    Copy-Item (Join-Path $root 'README.txt') (Join-Path $Destination 'FFmpeg-README.txt') -Force
} finally {
    Remove-Item $work -Recurse -Force
}

# Everything Captare asks of it: a build without one of these would only fail on a user's PC.
$exe = Join-Path $Destination 'ffmpeg.exe'
$has = (& $exe -hide_banner -filters) + (& $exe -hide_banner -devices) + (& $exe -hide_banner -encoders) + (& $exe -hide_banner -muxers) | Out-String
$need = 'ddagrab', 'gdigrab', 'lavfi', 'palettegen', 'paletteuse', 'libx264', 'libx265', 'libvpx-vp9', 'libaom-av1', 'libwebp_anim',
    'h264_nvenc', 'hevc_nvenc', 'h264_amf', 'hevc_amf', 'h264_qsv', 'hevc_qsv', 'aac', 'libopus', 'libmp3lame', 'apng', 'mpegts'
$missing = $need | Where-Object { $has -notmatch "(?m)\s$([regex]::Escape($_))\s" }
if ($missing) { throw "this ffmpeg build lacks: $($missing -join ', ')" }
Write-Output "ffmpeg $version in $Destination ($([math]::Round((Get-Item $exe).Length / 1MB)) MB)"
