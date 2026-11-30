@echo off
setlocal
set "MTUI_TERMINAL=windows-terminal"
set "MTUI_PREVIEW_EXE=%~dp0..\target\release\mtui.exe"
if exist "%MTUI_PREVIEW_EXE%" (
    start "" "%MTUI_PREVIEW_EXE%" --nerd-font-preview
) else (
    echo Build MTUI first with cargo build --release --bin mtui.
    pause
)
