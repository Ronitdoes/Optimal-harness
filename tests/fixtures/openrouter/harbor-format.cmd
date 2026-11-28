@echo off
setlocal EnableExtensions EnableDelayedExpansion
set "MILLI=%~1"
set "CURRENCY=%~2"
if not defined MILLI set "MILLI=0"
if not defined CURRENCY set "CURRENCY=USD"
set /a WHOLE=MILLI/1000
set /a FRAC=MILLI%%1000
if !FRAC! LSS 10 set "FRAC=00!FRAC!"
if !FRAC! LSS 100 set "FRAC=0!FRAC!"
echo !WHOLE!.!FRAC! !CURRENCY!
exit /b 0