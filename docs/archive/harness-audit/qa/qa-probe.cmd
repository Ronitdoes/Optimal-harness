@echo off
echo PROBE_START
if defined QA_7F3A9C (echo ERROR no nested expansion& exit /b 2)
for /f "delims=" %%o in ('echo CHILD') do echo GOT=%%o
echo PROBE_END
exit /b 0