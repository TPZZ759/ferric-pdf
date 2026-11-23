# Per-user Windows installer for PdfCraft (dev) — no admin rights required.
# Installs pdfcraft.exe, pdfcraft-cli.exe, pdfcraft-preview.dll (native 64-bit
# Outlook & File Explorer PDF Preview Handler), and offline OCR/font models.
# Works either from an extracted GitHub Release zip (binaries beside this script)
# or from a local source checkout (pass -SourceDir and -ModelsDir if needed).
param(
    [string]$SourceDir = '',
    [string]$ModelsDir = '',
    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA 'Programs\PdfCraftDev'),
    [switch]$SkipDefender
)

$ErrorActionPreference = 'Stop'

# Canonical COM CLSID matching apps/pdfcraft-preview/src/lib.rs & win32.rs
$PreviewClsid = '{FC89FAF2-5C5A-4206-9E63-6DD2DDAD732F}'
$PreviewHandlerGuid = '{8895b1c6-b41f-4c1c-a562-0d564250836f}'
$PrevHost64AppId = '{6d2b5079-2f0b-48dd-ab7f-97cec514d30b}'

# Resolve source binaries directory
if (-not $SourceDir) {
    if (Test-Path (Join-Path $PSScriptRoot 'pdfcraft.exe')) {
        $SourceDir = $PSScriptRoot
    } elseif (Test-Path (Join-Path $PSScriptRoot '..\target\release\pdfcraft.exe')) {
        $SourceDir = (Resolve-Path (Join-Path $PSScriptRoot '..\target\release')).Path
    } else {
        throw "Could not find pdfcraft.exe beside this script or in ..\target\release. Pass -SourceDir."
    }
}

$srcApp = Join-Path $SourceDir 'pdfcraft.exe'
$srcCli = Join-Path $SourceDir 'pdfcraft-cli.exe'
$srcPreview = Join-Path $SourceDir 'pdfcraft-preview.dll'
if (-not (Test-Path $srcPreview)) {
    $altPreview = Join-Path $SourceDir 'pdfcraft_preview.dll'
    if (Test-Path $altPreview) {
        $srcPreview = $altPreview
    }
}
if (-not (Test-Path $srcApp)) {
    throw "Missing pdfcraft.exe at $srcApp"
}

# Resolve models directory (OCR models + look-alike fonts)
if (-not $ModelsDir) {
    if (Test-Path (Join-Path $SourceDir 'models')) {
        $ModelsDir = Join-Path $SourceDir 'models'
    } elseif (Test-Path (Join-Path $PSScriptRoot '..\assets\models')) {
        $ModelsDir = (Resolve-Path (Join-Path $PSScriptRoot '..\assets\models')).Path
    }
}

# Run Windows Defender scan before installing
if (-not $SkipDefender) {
    $mp = Join-Path $env:ProgramFiles 'Windows Defender\MpCmdRun.exe'
    if (Test-Path $mp) {
        Write-Host "Scanning binaries with Windows Defender..."
        foreach ($bin in @($srcApp, $srcCli, $srcPreview)) {
            if ($bin -and (Test-Path $bin)) {
                $fullBin = (Resolve-Path $bin).Path
                & $mp -Scan -ScanType 3 -File $fullBin
                if ($LASTEXITCODE -ne 0) {
                    throw "Windows Defender scan failed or detected a threat in $fullBin (exit code $LASTEXITCODE)"
                }
            }
        }
    } else {
        Write-Warning "MpCmdRun.exe not found; skipped Defender pre-install scan."
    }
}

New-Item -ItemType Directory -Force $InstallDir | Out-Null
$dstApp = Join-Path $InstallDir 'pdfcraft.exe'
$dstCli = Join-Path $InstallDir 'pdfcraft-cli.exe'
$dstPreview = Join-Path $InstallDir 'pdfcraft-preview.dll'

# Ensure the installed app is not open
$running = Get-Process -Name pdfcraft -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $dstApp }
if ($running) {
    $visible = $running | Where-Object { $_.MainWindowHandle -ne 0 }
    if ($visible) {
        throw "Close the open PdfCraft (dev) window first, then run this script again."
    }
    $running | Stop-Process -Force
    Start-Sleep -Milliseconds 500
}

Copy-Item $srcApp $dstApp -Force
if (Test-Path $srcCli) {
    Copy-Item $srcCli $dstCli -Force
}

# Install native Outlook & File Explorer Preview Handler DLL (safe live-replace if prevhost.exe holds it)
$previewInstalled = $false
if (Test-Path $srcPreview) {
    $staleOld = "$dstPreview.old"
    if (Test-Path $staleOld) { Remove-Item $staleOld -Force -ErrorAction SilentlyContinue }
    if (Test-Path $dstPreview) {
        try {
            Copy-Item $srcPreview $dstPreview -Force
        } catch {
            # Windows allows renaming a DLL currently mapped into prevhost.exe so the new copy lands cleanly.
            Move-Item $dstPreview $staleOld -Force
            Copy-Item $srcPreview $dstPreview -Force
        }
    } else {
        Copy-Item $srcPreview $dstPreview -Force
    }
    $previewInstalled = $true
} else {
    Write-Warning "pdfcraft-preview.dll not found in $SourceDir; Outlook/Explorer PDF preview handler was not installed."
}

# Install models beside pdfcraft.exe so the app is fully self-contained and offline-ready
$dstModels = Join-Path $InstallDir 'models'
if ($ModelsDir -and (Test-Path $ModelsDir)) {
    $srcResolved = (Resolve-Path $ModelsDir).Path.TrimEnd('\')
    $dstResolved = if (Test-Path $dstModels) { (Resolve-Path $dstModels).Path.TrimEnd('\') } else { '' }
    if ($srcResolved -ne $dstResolved) {
        if (Test-Path $dstModels) {
            $item = Get-Item $dstModels -Force
            if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) {
                cmd /c rmdir "$dstModels" | Out-Null
            } else {
                Remove-Item -Recurse -Force $dstModels
            }
        }
        Write-Host "Copying OCR models and look-alike fonts to $dstModels..."
        Copy-Item -Recurse -Force $ModelsDir $dstModels
    }
} else {
    Write-Warning "No models folder found; OCR and look-alike font fallback will be unavailable until models are placed at $dstModels."
}

# Register per-user .pdf association in HKCU (no admin rights required)
$prog = 'PdfCraftDev.Document'
$cmd  = "`"$dstApp`" `"%1`""
$icon = "`"$dstApp`",0"
$docIcon = "`"$dstApp`",-2"

function Set-Key($path, $name, $value, [string]$root = 'HKCU:\Software') {
    $k = Join-Path $root $path
    if (-not (Test-Path $k)) { New-Item -Path $k -Force | Out-Null }
    if ($name -eq '') {
        Set-Item -Path $k -Value $value
    } else {
        New-ItemProperty -Path $k -Name $name -Value $value -PropertyType String -Force | Out-Null
    }
}

function Set-DwordKey($path, $name, [int]$value, [string]$root = 'HKCU:\Software') {
    $k = Join-Path $root $path
    if (-not (Test-Path $k)) { New-Item -Path $k -Force | Out-Null }
    New-ItemProperty -Path $k -Name $name -Value $value -PropertyType DWord -Force | Out-Null
}

Set-Key "Classes\$prog" '' 'PDF Document'
Set-Key "Classes\$prog\DefaultIcon" '' $docIcon
Set-Key "Classes\$prog\shell\open\command" '' $cmd
Set-Key 'Classes\.pdf\OpenWithProgids' $prog ''
Set-Key 'Classes\Applications\pdfcraft.exe' 'FriendlyAppName' 'PdfCraft (dev)'
Set-Key 'Classes\Applications\pdfcraft.exe\DefaultIcon' '' $docIcon
Set-Key 'Classes\Applications\pdfcraft.exe\SupportedTypes' '.pdf' ''
Set-Key 'Classes\Applications\pdfcraft.exe\shell\open\command' '' $cmd
Set-Key 'PdfCraftDev\Capabilities' 'ApplicationName' 'PdfCraft (dev)'
Set-Key 'PdfCraftDev\Capabilities' 'ApplicationDescription' 'PDF editor (development build)'
Set-Key 'PdfCraftDev\Capabilities' 'ApplicationIcon' $icon
Set-Key 'PdfCraftDev\Capabilities\FileAssociations' '.pdf' $prog
Set-Key 'RegisteredApplications' 'PdfCraft (dev)' 'Software\PdfCraftDev\Capabilities'

# Register native 64-bit PdfCraft COM Preview Handler (Outlook Classic & File Explorer)
$hklmRegistered = $false
if ($previewInstalled) {
    Set-Key "Classes\CLSID\$PreviewClsid" '' 'PdfCraft PDF Previewer'
    Set-Key "Classes\CLSID\$PreviewClsid" 'DisplayName' 'PdfCraft PDF Previewer'
    Set-Key "Classes\CLSID\$PreviewClsid" 'AppID' $PrevHost64AppId
    Set-DwordKey "Classes\CLSID\$PreviewClsid" 'EnablePreviewHandler' 1
    Set-Key "Classes\CLSID\$PreviewClsid\InprocServer32" '' $dstPreview
    Set-Key "Classes\CLSID\$PreviewClsid\InprocServer32" 'ThreadingModel' 'Apartment'

    Set-Key 'Microsoft\Windows\CurrentVersion\PreviewHandlers' $PreviewClsid 'PdfCraft PDF Previewer'
    Set-Key "Classes\.pdf\shellex\$PreviewHandlerGuid" '' $PreviewClsid
    Set-Key "Classes\$prog\shellex\$PreviewHandlerGuid" '' $PreviewClsid
    Set-Key "Classes\Applications\pdfcraft.exe\shellex\$PreviewHandlerGuid" '' $PreviewClsid

    # Some Classic Outlook builds also check HKLM\...\PreviewHandlers; register there automatically if elevated.
    $isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole(
        [Security.Principal.WindowsBuiltInRole]::Administrator
    )
    if ($isAdmin) {
        Set-Key 'Microsoft\Windows\CurrentVersion\PreviewHandlers' $PreviewClsid 'PdfCraft PDF Previewer' 'HKLM:\SOFTWARE'
        $hklmRegistered = $true
    }
}

# Create Start Menu shortcut
$startMenu = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\PdfCraft (dev).lnk'
try {
    $shell = New-Object -ComObject WScript.Shell
    $sc = $shell.CreateShortcut($startMenu)
    $sc.TargetPath = $dstApp
    $sc.WorkingDirectory = $InstallDir
    # WScript.Shell IconLocation requires an unquoted path (quotes break Start Menu & Taskbar icon resolution).
    $sc.IconLocation = "$dstApp,0"
    $sc.Description = 'PdfCraft (dev) PDF Editor'
    $sc.Save()
} catch {
    Write-Warning "Could not create Start Menu shortcut: $_"
}

# Notify Explorer that file associations and preview handlers changed
Add-Type -Namespace Win -Name ShellNotify -MemberDefinition '[DllImport("shell32.dll")] public static extern void SHChangeNotify(int e, uint f, System.IntPtr a, System.IntPtr b);'
[Win.ShellNotify]::SHChangeNotify(0x08000000, 0, [IntPtr]::Zero, [IntPtr]::Zero)

# Verify HKCU registration actually persisted
$regCheck = & reg.exe query 'HKCU\Software\RegisteredApplications' /v 'PdfCraft (dev)' 2>&1
if ($LASTEXITCODE -ne 0) {
    Write-Warning "Registry verification did not find PdfCraft (dev) under HKCU\Software\RegisteredApplications."
}
if ($previewInstalled) {
    $prevCheck = & reg.exe query "HKCU\Software\Classes\CLSID\$PreviewClsid\InprocServer32" /ve 2>&1
    if ($LASTEXITCODE -ne 0) {
        Write-Warning "Registry verification did not find PdfCraft preview handler COM registration."
    }
}

$hash = (Get-FileHash $dstApp -Algorithm SHA256).Hash.ToLowerInvariant()
$modelCount = if (Test-Path $dstModels) { (Get-ChildItem $dstModels -File).Count } else { 0 }

Write-Host ""
Write-Host "Installed:   $dstApp"
Write-Host "SHA-256:     $hash"
if ($previewInstalled) {
    $prevHash = (Get-FileHash $dstPreview -Algorithm SHA256).Hash.ToLowerInvariant()
    Write-Host "Previewer:   $dstPreview ($PreviewClsid)"
    Write-Host "Prev SHA256: $prevHash"
    if ($hklmRegistered) {
        Write-Host "Outlook Reg: HKCU + HKLM PreviewHandlers registered (restart Outlook if open)"
    } else {
        Write-Host "Outlook Reg: HKCU registered (no admin). Restart Outlook if open."
        Write-Host "             If Classic Outlook still asks for a previewer, approve it once in an elevated shell:"
        Write-Host "             reg add `"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\PreviewHandlers`" /v `"$PreviewClsid`" /t REG_SZ /d `"PdfCraft PDF Previewer`" /f"
    }
}
Write-Host "Models:      $modelCount files in $dstModels"
Write-Host "Start Menu:  $startMenu"
Write-Host "Association: Registered 'PdfCraft (dev)' for .pdf (Settings -> Default apps to make it default)"
