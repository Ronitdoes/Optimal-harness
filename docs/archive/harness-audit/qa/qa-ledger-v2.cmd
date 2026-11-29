@echo off
setlocal EnableExtensions DisableDelayedExpansion
call "%~dp0qa-ledger-validation-v2.cmd" %*
exit /b %ERRORLEVEL%