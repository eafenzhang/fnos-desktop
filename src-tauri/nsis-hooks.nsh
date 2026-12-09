; fnOS 桌面壳 —— NSIS 安装器钩子
;
; 卸载前删除「开机自启」写入的 HKCU Run 值（与 src/autostart.rs 的 RUN_KEY /
; RUN_VALUE_NAME 逐字一致，由 Rust 单测 `uninstall_hook_removes_the_same_run_value` 锁定）。
; 不删的话，用户卸载后每次登录 Windows 都会尝试启动一个已经不存在的 exe。

!macro NSIS_HOOK_PREUNINSTALL
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "fnOS Desktop"
!macroend
