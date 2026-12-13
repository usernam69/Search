@echo off
rem Builds Search for Windows with Cargo and puts the app in build\: one exe,
rem nothing beside it. Pages run in the WebView2 runtime Windows carries.
rem Needs Rust (rustup, MSVC host) and the Visual Studio 2022 C++ build tools
rem for the linker.
setlocal
cd /d "%~dp0"

if exist "%USERPROFILE%\.cargo\bin\cargo.exe" set "PATH=%USERPROFILE%\.cargo\bin;%PATH%"
where cargo >nul 2>&1 || (echo Rust is required: https://rustup.rs & goto :fail)

cargo build --release || goto :fail

if exist build rmdir /S /Q build
mkdir build || goto :fail
copy /Y target\release\Search.exe build\ >nul || goto :fail

echo.
echo Built build\Search.exe
exit /b 0

:fail
echo Build failed.
exit /b 1
