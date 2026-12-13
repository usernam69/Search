@echo off
rem Builds Search for Windows with Cargo and stages what ships in build\:
rem Search.exe and the CEF runtime beside it. Cargo downloads CEF once (the
rem cef crate's build script) and builds its C++ wrapper with CMake and MSVC.
rem Needs Rust (rustup, MSVC host), CMake, and the Visual Studio 2022 C++
rem build tools.
setlocal
cd /d "%~dp0"

if exist "%USERPROFILE%\.cargo\bin\cargo.exe" set "PATH=%USERPROFILE%\.cargo\bin;%PATH%"
if exist "%ProgramFiles%\CMake\bin\cmake.exe" set "PATH=%ProgramFiles%\CMake\bin;%PATH%"
where cargo >nul 2>&1 || (echo Rust is required: https://rustup.rs & goto :fail)
where cmake >nul 2>&1 || (echo CMake is required: winget install Kitware.CMake & goto :fail)

cargo build --release || goto :fail

rem ---- stage the app: the exe and the parts of CEF a page needs ----
rem Left out: every locale but en-US (Chromium falls back to it), and
rem dxcompiler.dll, which only WebGPU's newer shader path loads.
if exist build rmdir /S /Q build
mkdir build\locales || goto :fail
set "OUT=target\release"
copy /Y "%OUT%\Search.exe" build\ >nul || goto :fail
for %%F in (libcef.dll chrome_elf.dll d3dcompiler_47.dll vk_swiftshader.dll vulkan-1.dll vk_swiftshader_icd.json icudtl.dat v8_context_snapshot.bin resources.pak chrome_100_percent.pak chrome_200_percent.pak) do (
  copy /Y "%OUT%\%%F" build\ >nul || goto :fail
)
copy /Y "%OUT%\locales\en-US*.pak" build\locales\ >nul || goto :fail

echo.
echo Built build\Search.exe
exit /b 0

:fail
echo Build failed.
exit /b 1
