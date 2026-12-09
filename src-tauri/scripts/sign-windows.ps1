# Windows Authenticode signing hook for `tauri build` / `tauri-action`.
#
# Tauri 的 `bundle.windows.signCommand` 会在签名 app exe 与 NSIS 安装包时调用本脚本，
# `%1` 被替换成待签文件路径。
#
# 证书通过环境变量提供（CI Secrets；本地不设置则**跳过签名**并返回成功，保证无证书的
# 开发构建不受影响）：
#   WINDOWS_CERTIFICATE           base64 编码的 PFX
#   WINDOWS_CERTIFICATE_PASSWORD  PFX 密码
#
# 示例（GitHub Actions）：
#   env:
#     WINDOWS_CERTIFICATE: ${{ secrets.WINDOWS_CERTIFICATE }}
#     WINDOWS_CERTIFICATE_PASSWORD: ${{ secrets.WINDOWS_CERTIFICATE_PASSWORD }}
#
# 未签名安装包会触发 SmartScreen；签名后首次运行的警告才会按证书信誉收敛。

param(
  [Parameter(Mandatory = $true)]
  [string]$File
)

$ErrorActionPreference = 'Stop'

$b64 = $env:WINDOWS_CERTIFICATE
$password = $env:WINDOWS_CERTIFICATE_PASSWORD
if ([string]::IsNullOrWhiteSpace($b64) -or [string]::IsNullOrWhiteSpace($password)) {
  Write-Host "sign-windows: WINDOWS_CERTIFICATE not set; skipping signature for $File"
  exit 0
}

$tempPfx = Join-Path ([System.IO.Path]::GetTempPath()) ("fnos-sign-" + [guid]::NewGuid().ToString('N') + ".pfx")
try {
  [System.IO.File]::WriteAllBytes($tempPfx, [Convert]::FromBase64String($b64))

  $signtool = Get-ChildItem -Path "${env:ProgramFiles(x86)}\Windows Kits\10\bin\*\x64\signtool.exe" `
    -ErrorAction SilentlyContinue | Sort-Object FullName -Descending | Select-Object -First 1
  if (-not $signtool) {
    throw "signtool.exe not found (install Windows SDK)"
  }

  & $signtool.FullName sign /fd SHA256 /f $tempPfx /p $password `
    /tr http://timestamp.digicert.com /td SHA256 $File
  if ($LASTEXITCODE -ne 0) {
    throw "signtool failed with exit code $LASTEXITCODE for $File"
  }
  Write-Host "sign-windows: signed $File"
} finally {
  Remove-Item -LiteralPath $tempPfx -Force -ErrorAction SilentlyContinue
}
