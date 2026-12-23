# 下載 Google 開源字型 Noto Sans TC 的 Static（靜態）Regular 字重到 assets/fonts/。
# 用法（在專案根目錄）： pwsh -File scripts/fetch-font.ps1
#
# 原理：Google Fonts CSS API 對不支援 WOFF2 的舊版 User-Agent 會回傳「單一字重的靜態 TTF」網址，
# 因此取得的不是 Variable Font（可變字型在 egui 會渲染異常）。
$ErrorActionPreference = 'Stop'

$root = Split-Path -Parent $PSScriptRoot
$dir = Join-Path $root 'assets/fonts'
$out = Join-Path $dir 'NotoSansTC-Regular.ttf'
New-Item -ItemType Directory -Force $dir | Out-Null

$css = Invoke-WebRequest -UseBasicParsing -UserAgent 'Mozilla/4.0' `
    -Uri 'https://fonts.googleapis.com/css2?family=Noto+Sans+TC:wght@400'
$match = [regex]::Match($css.Content, 'url\((https://fonts\.gstatic\.com/[^)]+\.ttf)\)')
if (-not $match.Success) {
    throw '無法從 Google Fonts 取得靜態 TTF 網址，請改為手動下載（見 README）。'
}

Invoke-WebRequest -UseBasicParsing -Uri $match.Groups[1].Value -OutFile $out
$size = [math]::Round((Get-Item $out).Length / 1MB, 2)
Write-Host "已下載：$out（$size MB）"
