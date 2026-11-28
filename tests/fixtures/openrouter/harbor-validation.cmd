@echo off
setlocal EnableExtensions DisableDelayedExpansion
set "ACTION=%~1"
if not "%ACTION%"=="add" exit /b 2
set "AMOUNT=%~2"
set "CURRENCY=%~3"
set "NOTE=%~4"
if not defined AMOUNT goto missing
if not defined CURRENCY goto missing
call :valid_amount "%AMOUNT%" || exit /b 3
call :valid_currency "%CURRENCY%" || exit /b 4
call :valid_note "%NOTE%" || exit /b 5
call "%~dp0harbor-storage.cmd" append "%AMOUNT%" "%CURRENCY%" "%NOTE%" || exit /b 6
echo Entry added.
exit /b 0

:missing
echo Missing amount or currency. 1>&2
exit /b 2

:valid_amount
set "A=%~1"
if not defined A exit /b 1
if "%A:~0,1%"=="-" exit /b 1
if "%A:~0,1%"=="+" exit /b 1
set "DOTCOUNT=0"
set "REST=%A%"
:dotloop
if not "%REST:.=%"=="%REST%" (
    set /a DOTCOUNT+=1
    set "REST=%REST:.=%"
    goto dotloop
)
if %DOTCOUNT% GTR 1 exit /b 1
if %DOTCOUNT%==1 (
    for /f "tokens=1,2 delims=." %%a in ("%A%") do (
        set "WHOLE=%%a"
        set "FRAC=%%b"
    )
) else (
    set "WHOLE=%A%"
    set "FRAC=0"
)
if not defined WHOLE set "WHOLE=0"
if not defined FRAC set "FRAC=0"
call :digits "%WHOLE%" || exit /b 1
call :digits "%FRAC%" || exit /b 1
if not "%FRAC:~3,1%"=="" exit /b 1
exit /b 0

:digits
set "D=%~1"
if not defined D exit /b 1
for /f "delims=0123456789" %%c in ("%D%") do exit /b 1
exit /b 0

:valid_currency
set "C=%~1"
if not defined C exit /b 1
if not "%C%"=="USD" if not "%C%"=="EUR" if not "%C%"=="GBP" exit /b 1
exit /b 0

:valid_note
set "N=%~1"
if not defined N exit /b 0
for /f "delims=abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789 .,_-" %%c in ("%N%") do exit /b 1
exit /b 0