@echo off
setlocal EnableExtensions DisableDelayedExpansion
call "%~dp0qa-ledger-validation.cmd" %*
exit /b %ERRORLEVEL%