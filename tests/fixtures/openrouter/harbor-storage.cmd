@echo off
setlocal EnableExtensions EnableDelayedExpansion
set "LEDGER_FILE=%HARBOR_LEDGER_FILE%"
if not defined LEDGER_FILE set "LEDGER_FILE=%~dp0harbor-ledger-data.jsonl"
set "ACTION=%~1"
if "%ACTION%"=="append" goto append
if "%ACTION%"=="list" goto list
if "%ACTION%"=="total" goto total
exit /b 2

:append
set "AMOUNT=%~2"
set "CURRENCY=%~3"
set "NOTE=%~4"
if not exist "%LEDGER_FILE%" break > "%LEDGER_FILE%"
>>"%LEDGER_FILE%" echo {"amount":"%AMOUNT%","currency":"%CURRENCY%","note":"%NOTE%"}
exit /b 0

:list
if not exist "%LEDGER_FILE%" (
    echo No entries.
    exit /b 0
)
for /f "usebackq delims=" %%L in ("%LEDGER_FILE%") do echo %%L
exit /b 0

:total
set "WANT=%~2"
if not defined WANT set "WANT=USD"
set "TOTAL_MILLI=0"
set "COUNT=0"
if not exist "%LEDGER_FILE%" (
    call "%~dp0harbor-format.cmd" 0
    exit /b 0
)
for /f "usebackq tokens=2,4 delims=:,`" %%a in ("%LEDGER_FILE%") do (
    set "AM=%%a"
    set "CU=%%b"
    set "AM=!AM:"=!"
    set "CU=!CU:"=!"
    if "!CU!"=="!WANT!" (
        set /a COUNT+=1
        call :amount_milli "!AM!" M
        set /a TOTAL_MILLI+=M
    )
)
if %COUNT%==0 (
    echo No entries in %WANT%.
    exit /b 0
)
call "%~dp0harbor-format.cmd" !TOTAL_MILLI! %WANT%
exit /b 0

:amount_milli
set "A=%~1"
set "DOTCOUNT=0"
set "REST=%A%"
:dotloop
if not "!REST:.=!"=="!REST!" (
    set /a DOTCOUNT+=1
    set "REST=!REST:.=!"
    goto dotloop
)
if !DOTCOUNT!==1 (
    for /f "tokens=1,2 delims=." %%x in ("%A%") do (
        set "W=%%x"
        set "F=%%y"
    )
) else (
    set "W=%A%"
    set "F=0"
)
if not defined W set "W=0"
if not defined F set "F=0"
if "!F:~0,1!"=="" set "F=0"
if "!F:~1,1!"=="" set "F=!F!0"
if "!F:~2,1!"=="" set "F=!F!0"
set /a %~2=W*1000+F
exit /b 0