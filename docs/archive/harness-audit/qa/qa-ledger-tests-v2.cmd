@echo off
setlocal EnableExtensions EnableDelayedExpansion
set "app=%~dp0qa-ledger-v2.cmd"
set "capture=%~dp0qa-ledger-capture-v2.txt"
set "checks=0"
set "failures=0"
if exist "%~dp0qa-ledger-data-v2.tsv" del "%~dp0qa-ledger-data-v2.tsv"
call :expect create 1250 0 A0001 Alice 1250
call :expect deposit 250 0 A0001 1500
call :expect withdraw 200 0 A0001 1300
call :expect balance 1300 0 A0001
call :expect create -50 2 A0002 Bob -50
call :expect deposit abc 2 A0001 abc
call :expect withdraw 2000 3 A0001 2000
call :expect balance 1 4 ZZZZ
call :expect create 100 0 A0002 Bob 100
call :expect list 0 A0001 Alice 1500 A0002 Bob 100
call :expect create 1000 0 A0003 Carol 1000
call :expect withdraw 1000 0 A0003 0
call :expect 2
echo RESULT checks=%checks% failures=%failures%
if %failures% neq 0 exit /b 1
exit /b 0

:expect
set /a checks+=1
set "expected=%~2"
set "code=%~1"
set "label=%*"
call "%app%" %* >"%capture%" 2>nul
set "actual=!ERRORLEVEL!"
set "output="
for /f "delims=" %%o in ('type "%capture%"') do set "output=!output! %%o"
set "output=!output:~1!"
set "result=PASS"
if not "!output!"=="!expected!" set "result=FAIL"
if not "!actual!"=="!code!" set "result=FAIL"
echo !result! %checks% !label! expected=!code!:!expected! actual=!actual!:!output!
if "!result!"=="FAIL" set /a failures+=1
exit /b 0