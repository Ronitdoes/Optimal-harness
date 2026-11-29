@echo off
setlocal EnableExtensions DisableDelayedExpansion
set "file=%~dp0qa-ledger-data-v2.tsv"
set "id=%~1"
set "amount=%~2"
set "mode=%~3"
set "found=0"
set "balance=0"
if not defined id (
  echo ERROR account required
  exit /b 2
)
if /I "%id%"=="list" (
  if not exist "%file%" exit /b 0
  for /f "tokens=1,2,3* delims=	" %%a in ('type "%file%"') do echo %%a %%b %%c
  exit /b 0
)
if "%id%"=="balance" (
  if exist "%file%" for /f "tokens=1,3 delims=	" %%a in ('type "%file%"') do if /I "%%a"=="%id%" set "balance=%%b"
  echo %id% %balance%
  exit /b 0
)
call :account "%id%"
if errorlevel 1 exit /b 2
call :number "%amount%"
if errorlevel 1 (
  echo ERROR invalid amount
  exit /b 2
)
set /a amount=amount
if %amount% lss -1000 (
  echo ERROR amount out of range
  exit /b 2
)
if %amount% gtr 1000 (
  echo ERROR amount out of range
  exit /b 2
)
if "%mode%"=="0" set /a amount=-amount
if not "%mode%"=="0" if not "%mode%"=="1" (
  echo ERROR invalid operation
  exit /b 2
)
for /f "tokens=1,3* delims=	" %%a in ('type "%file%"') do (
  set "rowid=%%a"
  set "rowname=%%b"
  set "rowbalance=%%c"
  if /I "!rowid!"=="%id%" (
    set "found=1"
    set /a balance=rowbalance+amount
    if !balance! lss 0 (
      echo ERROR insufficient funds
      exit /b 3
    )
    if !balance! gtr 1000000 (
      echo ERROR balance out of range
      exit /b 2
    )
    echo !rowid!	!rowname!	!balance!>>"%file%.tmp"
  ) else (
    echo !rowid!	!rowname!	!rowbalance!>>"%file%.tmp"
  )
)
if "%found%"=="0" (
  del "%file%.tmp" 2>nul
  echo ERROR account not found
  exit /b 4
)
move /y "%file%.tmp" "%file%" >nul
echo %id% %balance%
exit /b 0

:account
set "digits=%~1"
if not "%digits:~0,1%"=="A" exit /b 1
set "digits=%digits:~1%"
if not defined digits exit /b 1
if not "%digits:~4,1%"=="" exit /b 1
for /f "tokens=1,2,3,4,5 delims=0123456789" %%a in ("%digits%") do set "nondigit=%%a%%b%%c%%d%%e"
if defined nondigit exit /b 1
set /a idnum=digits
if %idnum% lss 1 exit /b 1
if %idnum% gtr 9999 exit /b 1
exit /b 0

:number
set "digits=%~1"
if "%digits:~0,1%"=="-" set "digits=%digits:~1%"
if not defined digits exit /b 1
if not "%digits:~4,1%"=="" exit /b 1
set "nondigit="
for /f "tokens=1,2,3,4,5 delims=0123456789" %%a in ("%digits%") do set "nondigit=%%a%%b%%c%%d%%e"
if defined nondigit exit /b 1
set /a number=digits
exit /b 0