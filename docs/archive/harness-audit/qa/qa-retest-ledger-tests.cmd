@echo off
setlocal EnableExtensions EnableDelayedExpansion
set "app=%~dp0qa-ledger-v2.cmd"
set "checks=0"
set "failures=0"
if exist "%~dp0qa-ledger-data-v2.tsv" del "%~dp0qa-ledger-data-v2.tsv"
call :expect create 0 1250 A0001 Alice 1250
call :expect deposit 0 1500 A0001 250
call :expect withdraw 0 1300 A0001 200
call :expect balance 0 1300 A0001
call :expect create 2 -50 A0002 Bob -50
call :expect deposit 2 abc A0001 abc
call :expect withdraw 3 2000 A0001 2000
call :expect balance 4 1 ZZZZ
call :expect create 0 100 A0002 Bob 100
call :expect list 0 A0001 Alice 1500 A0002 Bob 100
call :expect create 0 1000 A0003 Carol 1000
call :expect withdraw 0 0 A0003 1000
call :expect unknown 2
echo RESULT checks=%checks% failures=%failures%
if %failures% neq 0 exit /b 1
exit /b 0

:expect
set /a checks+=1
set "command=%~1"
set "expected=%~2"
set "actual=%~3"
set "output="
for /f "delims=" %%o in ('call "%app%" %*') do set "output=!output! %%o"
set "output=!output:~1!"
set "result=PASS"
if not "!output!"=="!actual!" set "result=FAIL"
if not "%ERRORLEVEL%"=="!expected!" set "result=FAIL"
echo !result! %checks% %command% expected=!expected!:!actual! got=!ERRORLEVEL!:!output!
if "!result!"=="FAIL" set /a failures+=1
exit /b 0