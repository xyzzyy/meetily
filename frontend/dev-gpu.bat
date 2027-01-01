@echo off
REM Runs Meetily in development mode on Windows. build-gpu.bat holds the shared set-up.
call "%~dp0build-gpu.bat" dev
exit /b
