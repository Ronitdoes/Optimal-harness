@echo off
set /p value=<code.txt
if "%value%"=="correct" exit /b 0
exit /b 3
