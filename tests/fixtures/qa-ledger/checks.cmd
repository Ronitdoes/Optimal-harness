@echo off
setlocal EnableExtensions EnableDelayedExpansion
set "capture=%~dp0ledger-capture.txt"
set "checks=0"
set "failures=0"

call :check create 0 "A0001 1250" create A0001 Alice 1250
call :check deposit 0 "A0001 1500" deposit A0001 250
call :check withdraw 0 "A0001 1300" withdraw A0001 200
call :check balance 0 "A0001 1300" balance A0001
call :check negative-create 2 "ERROR invalid amount" create A0002 Bob -50
call :check malformed-deposit 2 "ERROR invalid amount" deposit A0001 abc
call :check missing-account 4 "ERROR account not found" balance A9999
call :check second-account 0 "A0002 100" create A0002 Bob 100
call :check overdraft 3 "ERROR insufficient funds" withdraw A0002 101
call :check list 0 "A0001 Alice 1300|A0002 Bob 100" list
call :check third-account 0 "A0003 1000" create A0003 Carol 1000
call :check withdraw-to-zero 0 "A0003 0" withdraw A0003 1000
call :check missing-command 2 "ERROR unknown command"

echo RESULT checks=!checks! failures=!failures!
if !failures! neq 0 exit /b 1
exit /b 0

:check
set /a checks+=1
set "label=%~1"
set "expected_exit=%~2"
set "expected_output=%~3"
"%ComSpec%" /D /S /C ""%~dp0ledger.cmd" %4 %5 %6 %7" >"!capture!" 2>&1
set "actual_exit=!errorlevel!"
set "actual_output="
for /f "usebackq delims=" %%L in ("!capture!") do (
    if defined actual_output (set "actual_output=!actual_output!|%%L") else set "actual_output=%%L"
)
if "!expected_exit!"=="!actual_exit!" if "!expected_output!"=="!actual_output!" (
    echo PASS !label!
    exit /b 0
)
set /a failures+=1
echo FAIL !label! expected=!expected_exit!:!expected_output! actual=!actual_exit!:!actual_output!
exit /b 0
