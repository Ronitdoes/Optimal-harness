@echo off
setlocal EnableExtensions DisableDelayedExpansion
if /I "%~1"=="run-tests" (
  call "%~dp0qa-ledger-tests-v2.cmd"
  exit /b %ERRORLEVEL%
)
call "%~dp0qa-ledger-dispatch-v2.cmd" %*
exit /b %ERRORLEVEL%