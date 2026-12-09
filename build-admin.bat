@echo off
setlocal EnableExtensions
title mftfind - Build NTFS MFT Index (Admin)

rem NOTE: this file is intentionally pure ASCII.
rem Windows cmd.exe parses .bat bytes using the OEM code page, so any
rem non-ASCII text here would be mojibake and could corrupt commands.

net session >nul 2>&1
if errorlevel 1 goto ELEVATE
goto ADMIN

:ELEVATE
echo Requesting administrator privileges, please confirm the UAC dialog...
powershell -NoProfile -NonInteractive -Command "Start-Process -FilePath '%~f0' -Verb RunAs"
if errorlevel 1 (
  echo [ERROR] Elevation failed.
  echo Please right-click this file and choose "Run as administrator".
  pause
)
exit /b

:ADMIN
echo ============================================
echo   mftfind - Build NTFS MFT Index (Admin)
echo ============================================
echo.

set "EXE=%~dp0target\release\mftfind.exe"
if not exist "%EXE%" (
  echo [ERROR] Not found: %EXE%
  echo Please run: cargo build --release --offline
  pause
  exit /b 1
)

"%EXE%" info -d C
echo.
"%EXE%" build -d C

echo.
echo ============================================
echo   Done. Query with normal privileges:
echo   "%EXE%" find -d C -n "*.rs" --stats
echo ============================================
pause
