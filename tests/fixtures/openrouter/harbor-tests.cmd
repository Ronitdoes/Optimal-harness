@echo off
setlocal EnableExtensions EnableDelayedExpansion
set "ROOT=%~dp0"
set "LEDGER=%ROOT%harbor-test-ledger-%RANDOM%.jsonl"
set "PASS=0"
set "FAIL=0"
set "OUT="
set "RC=0"

call :case "add 1.5 USD Coffee" 0
if not exist "%LEDGER%" set "FAIL=!FAIL!" & goto summary
call :case "add 2.25 USD Tea" 0
call :case "total USD equals 3.750" 0 "3.750 USD"
call :case "reject negative amount" 3
call :case "reject four decimals" 3
call :case "reject unknown currency" 4
call :case "add 1.00 EUR Euro" 0
call :case "total EUR equals 1.000" 0 "1.000 EUR"
call :case "list has four entries" 0

:summary
echo Tests passed: %PASS%
echo Tests failed: %FAIL%
if exist "%LEDGER%" del "%LEDGER%" >nul 2>&1
if %FAIL% GTR 0 exit /b 1
exit /b 0

:case
set "NAME=%~1"
set "EXPECTED_RC=%~2"
set "EXPECTED_OUT=%~3"
set "OUT="
set "RC=0"
if "%NAME%"=="add 1.5 USD Coffee" call "%ROOT%harbor-ledger.cmd" add 1.5 USD Coffee >nul
if "%NAME%"=="add 2.25 USD Tea" call "%ROOT%harbor-ledger.cmd" add 2.25 USD Tea >nul
if "%NAME%"=="total USD equals 3.750" call "%ROOT%harbor-ledger.cmd" total USD > "%ROOT%harbor-test-out.tmp"
if "%NAME%"=="reject negative amount" call "%ROOT%harbor-ledger.cmd" add -1 USD Bad >nul 2>&1
if "%NAME%"=="reject four decimals" call "%ROOT%harbor-ledger.cmd" add 1.2345 USD Bad >nul 2>&1
if "%NAME%"=="reject unknown currency" call "%ROOT%harbor-ledger.cmd" add 1.00 CAD Bad >nul 2>&1
if "%NAME%"=="add 1.00 EUR Euro" call "%ROOT%harbor-ledger.cmd" add 1.00 EUR Euro >nul
if "%NAME%"=="total EUR equals 1.000" call "%ROOT%harbor-ledger.cmd" total EUR > "%ROOT%harbor-test-out.tmp"
if "%NAME%"=="list has four entries" call "%ROOT%harbor-ledger.cmd" list > "%ROOT%harbor-test-out.tmp"
set "RC=%ERRORLEVEL%"
if not "%EXPECTED_RC%"=="%RC%" goto fail
if not defined EXPECTED_OUT goto pass
set /p OUT=<"%ROOT%harbor-test-out.tmp"
if not "!OUT!"=="%EXPECTED_OUT%" goto fail
goto pass

:pass
set /a PASS+=1
echo PASS: %NAME%
exit /b 0

:fail
set /a FAIL+=1
echo FAIL: %NAME% expected rc=%EXPECTED_RC% actual rc=%RC% out=!OUT!
exit /b 0