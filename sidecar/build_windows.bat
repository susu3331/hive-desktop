@echo off
setlocal
cd /d "%~dp0"
set "PY=py -3.12"
%PY% --version >nul 2>&1
if errorlevel 1 set "PY=py"
echo Using Python:
%PY% --version
echo [1/2] Installing Python dependencies and PyInstaller...
%PY% -m pip install -r requirements.txt pyinstaller
if errorlevel 1 exit /b 1
%PY% -c "import websocket; print('websocket-client', getattr(websocket, '__version__', '?'))"
if errorlevel 1 exit /b 1
echo [2/2] Building device_agent.exe...
%PY% -m PyInstaller --clean --noconfirm device_agent.spec
if errorlevel 1 exit /b 1
echo.
echo Done: dist\device_agent.exe
endlocal
