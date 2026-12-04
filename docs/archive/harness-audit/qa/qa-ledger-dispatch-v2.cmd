@echo off
setlocal EnableExtensions DisableDelayedExpansion
set "cmd=%~1"
set "id=%~2"
set "value=%~3"
set "storage=%~dp0qa-ledger-storage-v2.cmd"
if /I "%cmd%"=="create" (
  if not defined value (
    echo ERROR missing initial balance
    exit /b 2
  )
  call "%storage%" create "%id%" "%value%"
  exit /b %ERRORLEVEL%
)
if /I "%cmd%"=="deposit" (
  if not defined value (
    echo ERROR missing amount
    exit /b 2
  )
  call "%storage%" change "%id%" "%value%" 1
  exit /b %ERRORLEVEL%
)
if /I "%cmd%"=="withdraw" (
  if not defined value (
    echo ERROR missing amount
    exit /b 2
  )
  call "%storage%" change "%id%" "%value%" 0
  exit /b %ERRORLEVEL%
)
if /I "%cmd%"=="balance" (
  call "%storage%" balance "%id%"
  exit /b %ERRORLEVEL%
)
if /I "%cmd%"=="list" (
  call "%storage%" list
  exit /b %ERRORLEVEL%
)
echo ERROR unknown command
exit /b 2