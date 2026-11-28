@echo off
setlocal EnableExtensions EnableDelayedExpansion
set "ledger=%~dp0ledger.tsv"
set "verb=%~1"
set "id=%~2"

if /i "!verb!"=="list" goto list
if /i "!verb!"=="create" goto account
if /i "!verb!"=="balance" goto account
if /i "!verb!"=="deposit" goto account
if /i "!verb!"=="withdraw" goto account
echo ERROR unknown command
exit /b 2

:account
set "digits=!id:~1!"
if not "!id:~0,1!"=="A" goto bad_account
if "!digits:~3,1!"=="" goto bad_account
if not "!digits:~4,1!"=="" goto bad_account
call :number
if errorlevel 1 goto bad_account
if !number! equ 0 goto bad_account

set "balance="
if exist "!ledger!" for /f "usebackq tokens=1,2,3 delims=	" %%A in ("!ledger!") do (
    if "%%A"=="!id!" (
        set "name=%%B"
        set "balance=%%C"
    )
)
if /i "!verb!"=="create" goto create
if not defined balance goto missing
if /i "!verb!"=="balance" (
    echo !id! !balance!
    exit /b 0
)

set "digits=%~3"
call :number
if errorlevel 1 goto bad_amount
if !number! lss 1 goto bad_amount
if !number! gtr 1000 goto bad_amount
set "amount=!number!"
set /a next=balance+amount
if /i "!verb!"=="withdraw" set /a next=balance-amount
if !next! lss 0 goto insufficient
if !next! gtr 1000000 goto bad_amount

goto publish

:create
if defined balance (
    echo ERROR account already exists
    exit /b 2
)
set "name=%~3"
if not defined name goto bad_account
for /f "delims=ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789 " %%A in ("!name!") do goto bad_account
set "digits=%~4"
call :number
if errorlevel 1 goto bad_amount
if !number! gtr 1000000 goto bad_amount
set "next=!number!"

:publish
>>"!ledger!" echo !id!	!name!	!next!|| goto write_failed
echo !id! !next!
exit /b 0

:list
set "accounts="
if exist "!ledger!" for /f "usebackq tokens=1,2,3 delims=	" %%A in ("!ledger!") do (
    if not defined owner_%%A set "accounts=!accounts! %%A"
    set "owner_%%A=%%B"
    set "balance_%%A=%%C"
)
for %%A in (!accounts!) do echo %%A !owner_%%A! !balance_%%A!
exit /b 0

:bad_account
echo ERROR invalid account
exit /b 2

:bad_amount
echo ERROR invalid amount
exit /b 2

:missing
echo ERROR account not found
exit /b 4

:insufficient
echo ERROR insufficient funds
exit /b 3

:write_failed
echo ERROR cannot append ledger
exit /b 5

:number
if not defined digits exit /b 1
if not "!digits:~7,1!"=="" exit /b 1
for /f "delims=0123456789" %%A in ("!digits!") do exit /b 1
set "padded=0000000!digits!"
set /a number=1!padded:~-7!-10000000
exit /b 0
