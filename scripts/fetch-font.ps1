# 下載 Google 開源字型 Noto Sans TC 的 Static（靜態）字重到 assets/fonts/。
# 用法（在專案根目錄）：
#   pwsh -File scripts/fetch-font.ps1          只下載 Regular（程式內嵌用）
#   pwsh -File scripts/fetch-font.ps1 -Bold    另外下載 Bold（操作說明書 PDF 的粗體字用，不會內嵌進程式）
#
# 原理：Google Fonts CSS API 對不支援 WOFF2 的舊版 User-Agent 會回傳「單一字重的靜態 TTF」網址，
# 因此取得的不是 Variable Font（可變字型在 egui 會渲染異常）。
param(
    [switch]$Bold
)
$ErrorActionPreference = 'Stop'

$root = Split-Path -Parent $PSScriptRoot
$dir = Join-Path $root 'assets/fonts'
New-Item -ItemType Directory -Force $dir | Out-Null

function Get-StaticFont {
    param(
        [Parameter(Mandatory)][int]$Weight,
        [Parameter(Mandatory)][string]$FileName
    )
    $out = Join-Path $dir $FileName
    $css = Invoke-WebRequest -UseBasicParsing -UserAgent 'Mozilla/4.0' `
        -Uri "https://fonts.googleapis.com/css2?family=Noto+Sans+TC:wght@$Weight"
    $match = [regex]::Match($css.Content, 'url\((https://fonts\.gstatic\.com/[^)]+\.ttf)\)')
    if (-not $match.Success) {
        throw "無法從 Google Fonts 取得字重 $Weight 的靜態 TTF 網址，請改為手動下載（見 README）。"
    }

    Invoke-WebRequest -UseBasicParsing -Uri $match.Groups[1].Value -OutFile $out
    $size = [math]::Round((Get-Item $out).Length / 1MB, 2)
    Write-Host "已下載：$out（$size MB）"
}

Get-StaticFont -Weight 400 -FileName 'NotoSansTC-Regular.ttf'
if ($Bold) {
    Get-StaticFont -Weight 700 -FileName 'NotoSansTC-Bold.ttf'
}
