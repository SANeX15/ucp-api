@echo off
setlocal EnableDelayedExpansion

if "%BASE_URL%"=="" set "BASE_URL=http://127.0.0.1:3000"
set "LAST_JOB_ID="
set "TMP_DIR=%TEMP%\ucp-api-test-%RANDOM%"
mkdir "%TMP_DIR%" 2>nul

:menu
echo ========================================
echo  ucp-api test menu (%BASE_URL%)
if "%LAST_JOB_ID%"=="" (
    echo  Last job ID: ^<none^>
) else (
    echo  Last job ID: %LAST_JOB_ID%
)
echo ========================================
echo  1) Health check
echo  2) Create job
echo  3) Upload images (front required, back optional)
echo  4) Print job (warns ^& asks first)
echo  5) Job status
echo  6) Resolve NeedsReview job
echo  7) Auth failure (no token -^> 401)
echo  8) Bad input (invalid job -^> 400)
echo  9) Wrong image size (64x64 -^> 422)
echo 10) Run cargo test --workspace
echo 11) Start server with FakePrinter
echo  0) Quit
echo ========================================
set "CHOICE="
set /p "CHOICE=Choose an option: "
echo.

if "%CHOICE%"=="1" goto health
if "%CHOICE%"=="2" goto create_job
if "%CHOICE%"=="3" goto upload_images
if "%CHOICE%"=="4" goto print_job
if "%CHOICE%"=="5" goto job_status
if "%CHOICE%"=="6" goto resolve_job
if "%CHOICE%"=="7" goto auth_fail
if "%CHOICE%"=="8" goto bad_input
if "%CHOICE%"=="9" goto wrong_size
if "%CHOICE%"=="10" goto cargo_tests
if "%CHOICE%"=="11" goto start_server
if "%CHOICE%"=="0" goto quit
echo Invalid option: %CHOICE%
goto menu

:require_token
if "%API_TOKEN%"=="" (
    echo Error: API_TOKEN environment variable is not set.
    echo Example: set API_TOKEN=your-token
    exit /b 1
)
exit /b 0

:prompt_job_id
set "INPUT="
if "%LAST_JOB_ID%"=="" (
    set /p "INPUT=Job ID: "
) else (
    set /p "INPUT=Job ID [%LAST_JOB_ID%]: "
    if "!INPUT!"=="" set "INPUT=%LAST_JOB_ID%"
)
if "!INPUT!"=="" (
    echo Error: no job ID provided.
    exit /b 1
)
set "JOB_ID=!INPUT!"
set "LAST_JOB_ID=!INPUT!"
exit /b 0

:gen_bmp
rem Usage: call :gen_bmp "path" width height
powershell -NoProfile -Command "$bmp = New-Object System.Drawing.Bitmap(%2, %3, [System.Drawing.Imaging.PixelFormat]::Format24bppRgb); $g = [System.Drawing.Graphics]::FromImage($bmp); $g.Clear([System.Drawing.Color]::FromArgb(40,120,220)); $g.Dispose(); $bmp.Save('%~1', [System.Drawing.Imaging.ImageFormat]::Bmp); $bmp.Dispose()"
exit /b %errorlevel%

:health
echo -^> GET %BASE_URL%/health
curl.exe -sS -w "\nHTTP Status: %%{http_code}\n" "%BASE_URL%/health"
echo.
goto menu

:create_job
call :require_token || goto menu
set "CARD_TYPE="
set "COPIES="
set /p "CARD_TYPE=Card type [standard]: "
if "%CARD_TYPE%"=="" set "CARD_TYPE=standard"
set /p "COPIES=Copies [1]: "
if "%COPIES%"=="" set "COPIES=1"
echo -^> POST %BASE_URL%/jobs
curl.exe -sS -o "%TMP_DIR%\resp.json" -w "HTTP Status: %%{http_code}\n" -X POST "%BASE_URL%/jobs" -H "Authorization: Bearer %API_TOKEN%" -H "Content-Type: application/json" -d "{\"card_type\":\"%CARD_TYPE%\",\"copies\":%COPIES%}"
type "%TMP_DIR%\resp.json"
echo.
for /f "usebackq delims=" %%I in (`powershell -NoProfile -Command "try { $j = Get-Content -Raw '%TMP_DIR%\resp.json' | ConvertFrom-Json; if ($j.id) { $j.id } } catch {}"`) do set "LAST_JOB_ID=%%I"
if not "%LAST_JOB_ID%"=="" echo Saved last job ID: %LAST_JOB_ID%
echo.
goto menu

:upload_images
call :require_token || goto menu
call :prompt_job_id || goto menu
set "FRONT="
set "BACK="
set /p "FRONT=Front image path (blank to generate 1016x648 BMP): "
if "%FRONT%"=="" (
    set "FRONT=%TMP_DIR%\front_1016x648.bmp"
    call :gen_bmp "!FRONT!" 1016 648
    if errorlevel 1 (
        echo Failed to generate front BMP.
        goto menu
    )
    echo Generated front image: !FRONT!
)
set /p "BACK=Back image path (blank to skip, 'gen' to generate 1016x648 BMP): "
echo -^> POST %BASE_URL%/jobs/%JOB_ID%/images
if /i "%BACK%"=="gen" (
    set "BACK=%TMP_DIR%\back_1016x648.bmp"
    call :gen_bmp "!BACK!" 1016 648
    if errorlevel 1 (
        echo Failed to generate back BMP.
        goto menu
    )
    echo Generated back image: !BACK!
    curl.exe -sS -w "\nHTTP Status: %%{http_code}\n" -X POST "%BASE_URL%/jobs/%JOB_ID%/images" -H "Authorization: Bearer %API_TOKEN%" -F "front=@!FRONT!" -F "back=@!BACK!"
) else if "%BACK%"=="" (
    curl.exe -sS -w "\nHTTP Status: %%{http_code}\n" -X POST "%BASE_URL%/jobs/%JOB_ID%/images" -H "Authorization: Bearer %API_TOKEN%" -F "front=@!FRONT!"
) else (
    curl.exe -sS -w "\nHTTP Status: %%{http_code}\n" -X POST "%BASE_URL%/jobs/%JOB_ID%/images" -H "Authorization: Bearer %API_TOKEN%" -F "front=@!FRONT!" -F "back=@!BACK!"
)
echo.
goto menu

:print_job
call :require_token || goto menu
call :prompt_job_id || goto menu
echo WARNING: This calls POST /jobs/%JOB_ID%/print. If the server is connected
echo to a real printer, this will print a physical card!
set "CONFIRM="
set /p "CONFIRM=Proceed with printing job %JOB_ID%? [y/N]: "
if /i not "%CONFIRM%"=="y" (
    echo Print cancelled.
    echo.
    goto menu
)
echo -^> POST %BASE_URL%/jobs/%JOB_ID%/print
curl.exe -sS -w "\nHTTP Status: %%{http_code}\n" -X POST "%BASE_URL%/jobs/%JOB_ID%/print" -H "Authorization: Bearer %API_TOKEN%"
echo.
goto menu

:job_status
call :require_token || goto menu
call :prompt_job_id || goto menu
echo -^> GET %BASE_URL%/jobs/%JOB_ID%
curl.exe -sS -w "\nHTTP Status: %%{http_code}\n" "%BASE_URL%/jobs/%JOB_ID%" -H "Authorization: Bearer %API_TOKEN%"
echo.
goto menu

:resolve_job
call :require_token || goto menu
call :prompt_job_id || goto menu
set "COPIES_PRINTED="
set /p "COPIES_PRINTED=Confirmed total copies_printed: "
echo -^> POST %BASE_URL%/jobs/%JOB_ID%/resolve
curl.exe -sS -w "\nHTTP Status: %%{http_code}\n" -X POST "%BASE_URL%/jobs/%JOB_ID%/resolve" -H "Authorization: Bearer %API_TOKEN%" -H "Content-Type: application/json" -d "{\"copies_printed\":%COPIES_PRINTED%}"
echo.
goto menu

:auth_fail
echo -^> POST %BASE_URL%/jobs (NO Authorization header; expect 401)
curl.exe -sS -w "\nHTTP Status: %%{http_code}\n" -X POST "%BASE_URL%/jobs" -H "Content-Type: application/json" -d "{\"card_type\":\"standard\",\"copies\":1}"
echo.
goto menu

:bad_input
call :require_token || goto menu
echo -^> POST %BASE_URL%/jobs (copies=0; expect 400)
curl.exe -sS -w "\nHTTP Status: %%{http_code}\n" -X POST "%BASE_URL%/jobs" -H "Authorization: Bearer %API_TOKEN%" -H "Content-Type: application/json" -d "{\"card_type\":\"\",\"copies\":0}"
echo.
goto menu

:wrong_size
call :require_token || goto menu
call :prompt_job_id || goto menu
set "BAD_IMG=%TMP_DIR%\wrong_64x64.bmp"
call :gen_bmp "!BAD_IMG!" 64 64
if errorlevel 1 (
    echo Failed to generate bad BMP.
    goto menu
)
echo -^> POST %BASE_URL%/jobs/%JOB_ID%/images (64x64 BMP; expect 422)
curl.exe -sS -w "\nHTTP Status: %%{http_code}\n" -X POST "%BASE_URL%/jobs/%JOB_ID%/images" -H "Authorization: Bearer %API_TOKEN%" -F "front=@!BAD_IMG!"
echo.
goto menu

:cargo_tests
echo -^> cargo test --workspace
cargo test --workspace
echo.
goto menu

:start_server
call :require_token || goto menu
echo Starting ucp-api with PRINTER_BACKEND=fake in a new window...
start "ucp-api (FakePrinter)" cmd /c "set PRINTER_BACKEND=fake&& cargo run -p ucp-api"
echo.
goto menu

:quit
rmdir /s /q "%TMP_DIR%" 2>nul
endlocal
exit /b 0
