@echo off
REM Builds Meetily on Windows: sets up the Visual Studio environment, then runs
REM the package script, which detects the GPU and builds the native helpers.
REM dev-gpu.bat calls this file with "dev" to run the app in development mode.
setlocal

set "TASK=tauri:build"
if /i "%~1"=="dev" set "TASK=tauri:dev"
if not "%~1"=="" if /i not "%~1"=="dev" (
    echo Usage: build-gpu.bat [dev]
    echo.
    echo   build-gpu.bat       Build the production app
    echo   build-gpu.bat dev   Run the app in development mode ^(same as dev-gpu.bat^)
    echo.
    echo The GPU is detected automatically. Set TAURI_GPU_FEATURE to cuda, vulkan,
    echo openblas or none to choose the backend yourself.
    exit /b 1
)

REM whisper-rs-sys needs libclang. Keep a path the user already set.
if not defined LIBCLANG_PATH if exist "%ProgramFiles%\LLVM\bin\libclang.dll" set "LIBCLANG_PATH=%ProgramFiles%\LLVM\bin"

REM vswhere finds every Visual Studio edition and install folder. Prefer 2022,
REM then take the newest other version from 2019 on.
set "PATH=%PATH%;%ProgramFiles(x86)%\Microsoft Visual Studio\Installer"
set "VS_PATH="
for /f "usebackq delims=" %%i in (`vswhere -latest -products * -version "[17.0,18.0)" -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath 2^>nul`) do set "VS_PATH=%%i"
if not defined VS_PATH for /f "usebackq delims=" %%i in (`vswhere -latest -products * -version "16.0" -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath 2^>nul`) do set "VS_PATH=%%i"

REM vcvars64.bat selects the installed toolset and Windows SDK. Do not override
REM LIB, INCLUDE or PATH after it: fixed versions break on other machines.
if defined VS_PATH (
    echo Using Visual Studio from "%VS_PATH%"
    call "%VS_PATH%\VC\Auxiliary\Build\vcvars64.bat" >nul
) else (
    echo Warning: Visual Studio with the C++ tools was not found. Trying the build anyway.
)

cd /d "%~dp0"

REM A dev server left over from an earlier run blocks the new one. Stop only a
REM Node.js process that listens on exactly port 3118 ^(foreign address ends in :0^).
if "%TASK%"=="tauri:dev" for /f "tokens=5" %%p in ('netstat -ano ^| findstr /r /c:":3118  *[^ ]*:0 "') do (
    taskkill /f /fi "PID eq %%p" /fi "IMAGENAME eq node.exe" >nul 2>&1
)

set "PKG_MGR=pnpm"
where pnpm >nul 2>&1 || set "PKG_MGR=npm"
call %PKG_MGR% run %TASK%
exit /b
