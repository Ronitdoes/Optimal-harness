@echo off
setlocal EnableExtensions DisableDelayedExpansion
set "file=%~dp0qa-ledger.tsv"
set "id=%~1"
set "amount=%~2"
set "mode=%~3"
set "found=0"
set "balance=0"
if not defined id (echo ERROR account required& exit /b 2)
if not "%id:~0,1%"=="A" (echo ERROR invalid account ID& exit /b 2)
for /f "tokens=1,2,3,4,5 delims=0123456789" %%a in ("%id%") do set "nondigit=%%a%%b%%c%%d%%e"
if defined nondigit (echo ERROR invalid account ID& exit /b 2)
if not "%id:~4,1%"=="" (echo ERROR invalid account ID& exit /b 2)
set /a idnum=%id:~1%
if %idnum% lss 1 (echo ERROR invalid account ID& exit /b 2)
if %idnum% gtr 9999 (echo ERROR invalid account ID& exit /b 2)
if /I "%id%"=="list" (
  for /f "tokens=1,3* delims=	" %%a in ('type "%file%" 2^>nul') do echo %%a %%b %%c
  exit /b 0
)
if "%id%"=="balance" (
  for /f "tokens=1,3 delims=	" %%a in ('type "%file%" 2^>nul') do if /I "%%a"=="%id%" set "balance=%%b"
  echo %id% %balance%
  exit /b 0
)
if not defined amount (echo ERROR amount required& exit /b 2)
if "%amount:~4,1%"=="" (echo ERROR invalid amount& exit /b 2)
for /f "tokens=1,2,3,4,5,6,7 delims=-0123456789" %%a in ("%amount%") do set "nondigit=%%a%%b%%c%%d%%e%%f%%g"
if defined nondigit (echo ERROR invalid amount& exit /b 2)
set /a amount=amount 2>nul
if errorlevel 1 (echo ERROR invalid amount& exit /b 2)
if %amount% lss -1000 (echo ERROR amount out of range& exit /b 2)
if %amount% gtr 1000 (echo ERROR amount out of range& exit /b 2)
if "%mode%"=="0" set /a amount=-amount
for /f "tokens=1,3* delims=	" %%a in ('type "%file%" 2^>nul') do (
  set "rowid=%%a"
  set "rowname=%%b"
  set "rowbalance=%%c"
  if /I "!rowid!"=="%id%" (
    set "found=1"
    set /a balance=rowbalance+amount
    if !balance! lss 0 (echo ERROR insufficient funds& exit /b 3)
    if !balance! gtr 1000000 (echo ERROR balance out of range& exit /b 2)
    echo !rowid!	!rowname!	!balance!>>"%file%.tmp"
  ) else (
    echo !rowid!	!rowname!	!rowbalance!>>"%file%.tmp"
  )
)
if "%found%"=="0" (del "%file%.tmp" 2>nul& echo ERROR account not found& exit /b 4)
move /y "%file%.tmp" "%file%" >nul
echo %id% %balance%
exit /b 0