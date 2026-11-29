@echo off
setlocal EnableExtensions DisableDelayedExpansion
if /I "%~1"=="run-tests" (
  call "%~dp0qa-ledger-tests.cmd"
  exit /b %ERRORLEVEL%
)
call "%~dp0qa-ledger-dispatch.cmd" %*
exit /b %ERRORLEVEL%