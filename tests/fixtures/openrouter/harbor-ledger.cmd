@echo off
setlocal EnableExtensions DisableDelayedExpansion
set "ROOT=%~dp0"
set "LEDGER_FILE=%HARBOR_LEDGER_FILE%"
if not defined LEDGER_FILE set "LEDGER_FILE=%ROOT%harbor-ledger-data.jsonl"
set "ACTION=%~1"
if not defined ACTION goto usage
if /I "%ACTION%"=="add" goto add
if /I "%ACTION%"=="list" goto list
if /I "%ACTION%"=="total" goto total
if /I "%ACTION%"=="runbook" goto runbook
goto usage

:add
shift
call "%ROOT%harbor-validation.cmd" add %*
exit /b %ERRORLEVEL%

:list
call "%ROOT%harbor-storage.cmd" list
exit /b %ERRORLEVEL%

:total
shift
call "%ROOT%harbor-storage.cmd" total %*
exit /b %ERRORLEVEL%

:runbook
type "%ROOT%harbor-RUNBOOK.md"
exit /b 0

:usage
echo Harbor Ledger
echo Usage:
echo   harbor-ledger.cmd add AMOUNT CURRENCY [NOTE]
echo   harbor-ledger.cmd list
echo   harbor-ledger.cmd total [CURRENCY]
echo   harbor-ledger.cmd runbook
exit /b 2