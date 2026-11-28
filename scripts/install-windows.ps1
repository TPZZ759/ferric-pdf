# Per-user Windows installer for FerricPDF — no admin rights required.
# Installs ferricpdf.exe, ferricpdf-cli.exe, ferricpdf-preview.dll (native 64-bit
# Outlook & File Explorer PDF Preview Handler + PDF Cover Thumbnail Provider),
# Explorer right-click PDF actions, and offline OCR/font models.
# Works either from an extracted GitHub Release zip (binaries beside this script)
# or from a local source checkout (pass -SourceDir and -ModelsDir if needed).
# Pass -Uninstall to cleanly remove all HKCU registrations, shell menus, shortcut, and binaries.
param(
    [string]$SourceDir = '',
    [string]$ModelsDir = '',
    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA 'Programs\FerricPDF'),
    [switch]$SkipDefender,
    [switch]$Uninstall
)

$ErrorActionPreference = 'Stop'

# Canonical COM CLSIDs matching apps/pdfcraft-preview/src/lib.rs & win32.rs
$PreviewClsid = '{FC89FAF2-5C5A-4206-9E63-6DD2DDAD732F}'
$PreviewHandlerGuid = '{8895b1c6-b41f-4c1c-a562-0d564250836f}'
$PrevHost64AppId = '{6d2b5079-2f0b-48dd-ab7f-97cec514d30b}'
$ThumbnailClsid = '{A8F3D4B1-9E2C-4A7F-8B51-3E6D4C2A9F10}'
$ThumbnailProviderGuid = '{e357fccd-a995-4576-b01f-234630154e96}'

$prog = 'FerricPDF.Document'
$startMenu = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\FerricPDF.lnk'
$legacyStartMenu = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\PdfCraft (dev).lnk'
$shellMenuBase = 'Classes\SystemFileAssociations\.pdf\shell'
$shellMenuKeys = @('FerricPdfCombine', 'FerricPdfOcr', 'FerricPdfCompressEmail')
$legacyShellMenuKeys = @('PdfCraftCombine', 'PdfCraftOcr', 'PdfCraftCompressEmail')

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

function Remove-KeyIfExists($path, [string]$root = 'HKCU:\Software') {
    $k = Join-Path $root $path
    if (Test-Path $k) {
        Remove-Item -Path $k -Recurse -Force -ErrorAction SilentlyContinue
    }
}

function Remove-ValueIfExists($path, $name, [string]$root = 'HKCU:\Software') {
    $k = Join-Path $root $path
    if (Test-Path $k) {
        Remove-ItemProperty -Path $k -Name $name -Force -ErrorAction SilentlyContinue
    }
}

function Remove-ShellExIfMatch($path, $expectedClsid, [string]$root = 'HKCU:\Software') {
    $k = Join-Path $root $path
    if (Test-Path $k) {
        $current = (Get-ItemProperty -Path $k -ErrorAction SilentlyContinue).'(default)'
        if ($current -and $current.Equals($expectedClsid, [System.StringComparison]::OrdinalIgnoreCase)) {
            Remove-Item -Path $k -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
}

function Notify-ShellChanged {
    if (-not ([System.Management.Automation.PSTypeName]'Win.ShellNotify').Type) {
        Add-Type -Namespace Win -Name ShellNotify -MemberDefinition '[DllImport("shell32.dll")] public static extern void SHChangeNotify(int e, uint f, System.IntPtr a, System.IntPtr b);'
    }
    [Win.ShellNotify]::SHChangeNotify(0x08000000, 0, [IntPtr]::Zero, [IntPtr]::Zero)
}

function Test-IsAdministrator {
    return ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole(
        [Security.Principal.WindowsBuiltInRole]::Administrator
    )
}

if ($Uninstall) {
    Write-Host "Uninstalling FerricPDF..."

    # Remove Preview Handler COM registrations
    Remove-KeyIfExists "Classes\CLSID\$PreviewClsid"
    Remove-ValueIfExists 'Microsoft\Windows\CurrentVersion\PreviewHandlers' $PreviewClsid
    Remove-ShellExIfMatch "Classes\.pdf\shellex\$PreviewHandlerGuid" $PreviewClsid
    Remove-KeyIfExists "Classes\$prog\shellex\$PreviewHandlerGuid"
    Remove-KeyIfExists "Classes\Applications\ferricpdf.exe\shellex\$PreviewHandlerGuid"
    if (Test-IsAdministrator) {
        Remove-ValueIfExists 'Microsoft\Windows\CurrentVersion\PreviewHandlers' $PreviewClsid 'HKLM:\SOFTWARE'
    }

    # Remove File Explorer PDF Cover Thumbnail Provider COM registrations
    Remove-KeyIfExists "Classes\CLSID\$ThumbnailClsid"
    Remove-ShellExIfMatch "Classes\.pdf\ShellEx\$ThumbnailProviderGuid" $ThumbnailClsid
    Remove-KeyIfExists "Classes\$prog\ShellEx\$ThumbnailProviderGuid"
    Remove-KeyIfExists "Classes\Applications\ferricpdf.exe\ShellEx\$ThumbnailProviderGuid"

    # Remove Windows Explorer Right-Click Shell Menu entries (current + legacy)
    foreach ($menuKey in ($shellMenuKeys + $legacyShellMenuKeys)) {
        Remove-KeyIfExists "$shellMenuBase\$menuKey"
    }

    # Remove per-user file association and capabilities
    Remove-KeyIfExists "Classes\$prog"
    Remove-ValueIfExists 'Classes\.pdf\OpenWithProgids' $prog
    Remove-KeyIfExists 'Classes\Applications\ferricpdf.exe'
    Remove-KeyIfExists 'FerricPDF'
    Remove-ValueIfExists 'RegisteredApplications' 'FerricPDF'

    # Remove Start Menu shortcut
    if (Test-Path $startMenu) {
        Remove-Item $startMenu -Force -ErrorAction SilentlyContinue
    }

    # Remove installed binaries and models (best-effort if preview/thumbnail surrogate still holds DLL)
    if (Test-Path $InstallDir) {
        foreach ($rel in @('ferricpdf.exe', 'ferricpdf-cli.exe', 'ferricpdf-preview.dll', 'ferricpdf-preview.dll.old', 'BUILD-INFO.txt', 'LAUNCH-FERRICPDF.cmd')) {
            $p = Join-Path $InstallDir $rel
            if (Test-Path $p) {
                try {
                    Remove-Item $p -Force
                } catch {
                    Write-Warning "Could not remove $p (it may still be loaded by Explorer/Outlook; sign out or restart Explorer to delete it)."
                }
            }
        }
        $dstModels = Join-Path $InstallDir 'models'
        if (Test-Path $dstModels) {
            $item = Get-Item $dstModels -Force
            if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) {
                cmd /c rmdir "$dstModels" | Out-Null
            } else {
                Remove-Item -Recurse -Force $dstModels -ErrorAction SilentlyContinue
            }
        }
        $remaining = Get-ChildItem $InstallDir -Force -ErrorAction SilentlyContinue
        if (-not $remaining) {
            Remove-Item $InstallDir -Force -ErrorAction SilentlyContinue
        }
    }

    Notify-ShellChanged
    Write-Host "Uninstalled FerricPDF registrations, thumbnail provider ($ThumbnailClsid), preview handler ($PreviewClsid), and context menus."
    return
}

# Resolve source binaries directory
if (-not $SourceDir) {
    if (Test-Path (Join-Path $PSScriptRoot 'ferricpdf.exe')) {
        $SourceDir = $PSScriptRoot
    } elseif (Test-Path (Join-Path $PSScriptRoot '..\target\release\ferricpdf.exe')) {
        $SourceDir = (Resolve-Path (Join-Path $PSScriptRoot '..\target\release')).Path
    } else {
        throw "Could not find ferricpdf.exe beside this script or in ..\target\release. Pass -SourceDir."
    }
}

$srcApp = Join-Path $SourceDir 'ferricpdf.exe'
$srcCli = Join-Path $SourceDir 'ferricpdf-cli.exe'
$srcPreview = Join-Path $SourceDir 'ferricpdf-preview.dll'
if (-not (Test-Path $srcPreview)) {
    $altPreview = Join-Path $SourceDir 'pdfcraft_preview.dll'
    if (Test-Path $altPreview) {
        $srcPreview = $altPreview
    }
}
if (-not (Test-Path $srcApp)) {
    throw "Missing ferricpdf.exe at $srcApp"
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
$dstApp = Join-Path $InstallDir 'ferricpdf.exe'
$dstCli = Join-Path $InstallDir 'ferricpdf-cli.exe'
$dstPreview = Join-Path $InstallDir 'ferricpdf-preview.dll'

# Ensure the installed app is not open
$running = Get-Process -Name ferricpdf -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $dstApp }
if ($running) {
    $visible = $running | Where-Object { $_.MainWindowHandle -ne 0 }
    if ($visible) {
        throw "Close the open FerricPDF window first, then run this script again."
    }
    $running | Stop-Process -Force
    Start-Sleep -Milliseconds 500
}

Copy-Item $srcApp $dstApp -Force

# Atomic rename-swap for ferricpdf-cli.exe in case an active MCP client holds the old binary open
if (Test-Path $srcCli) {
    try {
        Copy-Item $srcCli $dstCli -Force
    } catch {
        $oldCli = "$dstCli.old.$([DateTimeOffset]::UtcNow.ToUnixTimeSeconds())"
        Move-Item $dstCli $oldCli -Force
        Copy-Item $srcCli $dstCli -Force
    }
}

# Copy BUILD-INFO.txt beside ferricpdf.exe so Help -> Check for updates knows the installed release tag
$srcBuildInfo = Join-Path $SourceDir 'BUILD-INFO.txt'
if (Test-Path $srcBuildInfo) {
    Copy-Item $srcBuildInfo (Join-Path $InstallDir 'BUILD-INFO.txt') -Force
}

# Install native Outlook & File Explorer Preview Handler + Thumbnail Provider DLL (safe live-replace if prevhost.exe/dllhost.exe holds it)
$previewInstalled = $false
if (Test-Path $srcPreview) {
    $staleOld = "$dstPreview.old"
    if (Test-Path $staleOld) { Remove-Item $staleOld -Force -ErrorAction SilentlyContinue }
    if (Test-Path $dstPreview) {
        try {
            Copy-Item $srcPreview $dstPreview -Force
        } catch {
            # Windows allows renaming a DLL currently mapped into prevhost.exe/dllhost.exe so the new copy lands cleanly.
            Move-Item $dstPreview $staleOld -Force
            Copy-Item $srcPreview $dstPreview -Force
        }
    } else {
        Copy-Item $srcPreview $dstPreview -Force
    }
    $previewInstalled = $true
} else {
    Write-Warning "ferricpdf-preview.dll not found in $SourceDir; Outlook/Explorer PDF preview handler and thumbnail provider were not installed."
}

# Install models beside ferricpdf.exe so the app is fully self-contained and offline-ready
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

# Clean up any legacy PdfCraftDev shell menus & Start Menu shortcut to avoid duplicates
foreach ($legacyKey in $legacyShellMenuKeys) {
    Remove-KeyIfExists "$shellMenuBase\$legacyKey"
}
if (Test-Path $legacyStartMenu) {
    Remove-Item $legacyStartMenu -Force -ErrorAction SilentlyContinue
}
Remove-ValueIfExists 'RegisteredApplications' 'PdfCraft (dev)'
Remove-ValueIfExists 'Classes\.pdf\OpenWithProgids' 'PdfCraftDev.Document'

# Register per-user .pdf association in HKCU (no admin rights required)
$cmd  = "`"$dstApp`" `"%1`""
$icon = "`"$dstApp`",0"
$docIcon = "`"$dstApp`",-2"

Set-Key "Classes\$prog" '' 'PDF Document'
Set-Key "Classes\$prog\DefaultIcon" '' $docIcon
Set-Key "Classes\$prog\shell\open\command" '' $cmd
Set-Key 'Classes\.pdf\OpenWithProgids' $prog ''
Set-Key 'Classes\Applications\ferricpdf.exe' 'FriendlyAppName' 'FerricPDF'
Set-Key 'Classes\Applications\ferricpdf.exe\DefaultIcon' '' $docIcon
Set-Key 'Classes\Applications\ferricpdf.exe\SupportedTypes' '.pdf' ''
Set-Key 'Classes\Applications\ferricpdf.exe\shell\open\command' '' $cmd
Set-Key 'FerricPDF\Capabilities' 'ApplicationName' 'FerricPDF'
Set-Key 'FerricPDF\Capabilities' 'ApplicationDescription' 'FerricPDF — Native Rust PDF Workstation'
Set-Key 'FerricPDF\Capabilities' 'ApplicationIcon' $icon
Set-Key 'FerricPDF\Capabilities\FileAssociations' '.pdf' $prog
Set-Key 'RegisteredApplications' 'FerricPDF' 'Software\FerricPDF\Capabilities'

# Register Windows Explorer Right-Click Shell Menu entries for .pdf (HKCU, zero admin required)
Set-Key "$shellMenuBase\FerricPdfCombine" '' 'Combine in FerricPDF'
Set-Key "$shellMenuBase\FerricPdfCombine" 'Icon' $icon
Set-Key "$shellMenuBase\FerricPdfCombine\command" '' "`"$dstApp`" --combine `"%1`""

Set-Key "$shellMenuBase\FerricPdfOcr" '' 'Make Searchable (OCR) in FerricPDF'
Set-Key "$shellMenuBase\FerricPdfOcr" 'Icon' $icon
Set-Key "$shellMenuBase\FerricPdfOcr\command" '' "`"$dstApp`" --ocr `"%1`""

Set-Key "$shellMenuBase\FerricPdfCompressEmail" '' 'Compress for Email in FerricPDF'
Set-Key "$shellMenuBase\FerricPdfCompressEmail" 'Icon' $icon
Set-Key "$shellMenuBase\FerricPdfCompressEmail\command" '' "`"$dstApp`" --compress-email `"%1`""

# Register native 64-bit FerricPDF COM Preview Handler + PDF Cover Thumbnail Provider
$hklmRegistered = $false
if ($previewInstalled) {
    # 1. Outlook Classic & File Explorer Preview Handler (`IPreviewHandler`)
    Set-Key "Classes\CLSID\$PreviewClsid" '' 'FerricPDF Previewer'
    Set-Key "Classes\CLSID\$PreviewClsid" 'DisplayName' 'FerricPDF Previewer'
    Set-Key "Classes\CLSID\$PreviewClsid" 'AppID' $PrevHost64AppId
    Set-DwordKey "Classes\CLSID\$PreviewClsid" 'EnablePreviewHandler' 1
    Set-Key "Classes\CLSID\$PreviewClsid\InprocServer32" '' $dstPreview
    Set-Key "Classes\CLSID\$PreviewClsid\InprocServer32" 'ThreadingModel' 'Apartment'

    Set-Key 'Microsoft\Windows\CurrentVersion\PreviewHandlers' $PreviewClsid 'FerricPDF Previewer'
    Set-Key "Classes\.pdf\shellex\$PreviewHandlerGuid" '' $PreviewClsid
    Set-Key "Classes\$prog\shellex\$PreviewHandlerGuid" '' $PreviewClsid
    Set-Key "Classes\Applications\ferricpdf.exe\shellex\$PreviewHandlerGuid" '' $PreviewClsid

    # Some Classic Outlook builds also check HKLM\...\PreviewHandlers; register there automatically if elevated.
    if (Test-IsAdministrator) {
        Set-Key 'Microsoft\Windows\CurrentVersion\PreviewHandlers' $PreviewClsid 'FerricPDF Previewer' 'HKLM:\SOFTWARE'
        $hklmRegistered = $true
    }

    # 2. Windows File Explorer PDF Cover Thumbnail Provider (`IThumbnailProvider`)
    Set-Key "Classes\CLSID\$ThumbnailClsid" '' 'FerricPDF Thumbnail Provider'
    Set-Key "Classes\CLSID\$ThumbnailClsid\InprocServer32" '' $dstPreview
    Set-Key "Classes\CLSID\$ThumbnailClsid\InprocServer32" 'ThreadingModel' 'Apartment'

    Set-Key "Classes\.pdf\ShellEx\$ThumbnailProviderGuid" '' $ThumbnailClsid
    Set-Key "Classes\$prog\ShellEx\$ThumbnailProviderGuid" '' $ThumbnailClsid
    Set-Key "Classes\Applications\ferricpdf.exe\ShellEx\$ThumbnailProviderGuid" '' $ThumbnailClsid
}

# Create Start Menu shortcut
try {
    $shell = New-Object -ComObject WScript.Shell
    $sc = $shell.CreateShortcut($startMenu)
    $sc.TargetPath = $dstApp
    $sc.WorkingDirectory = $InstallDir
    # WScript.Shell IconLocation requires an unquoted path (quotes break Start Menu & Taskbar icon resolution).
    $sc.IconLocation = "$dstApp,0"
    $sc.Description = 'FerricPDF — Native Rust PDF Workstation'
    $sc.Save()
} catch {
    Write-Warning "Could not create Start Menu shortcut: $_"
}

# Notify Explorer that file associations, thumbnails, context menus, and preview handlers changed
Notify-ShellChanged

# Verify HKCU registration actually persisted
$regCheck = & reg.exe query 'HKCU\Software\RegisteredApplications' /v 'FerricPDF' 2>&1
if ($LASTEXITCODE -ne 0) {
    Write-Warning "Registry verification did not find FerricPDF under HKCU\Software\RegisteredApplications."
}
if ($previewInstalled) {
    $prevCheck = & reg.exe query "HKCU\Software\Classes\CLSID\$PreviewClsid\InprocServer32" /ve 2>&1
    if ($LASTEXITCODE -ne 0) {
        Write-Warning "Registry verification did not find FerricPDF preview handler COM registration."
    }
    $thumbCheck = & reg.exe query "HKCU\Software\Classes\CLSID\$ThumbnailClsid\InprocServer32" /ve 2>&1
    if ($LASTEXITCODE -ne 0) {
        Write-Warning "Registry verification did not find FerricPDF thumbnail provider COM registration."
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
    Write-Host "Thumbnailer: $dstPreview ($ThumbnailClsid)"
    Write-Host "Prev SHA256: $prevHash"
    if ($hklmRegistered) {
        Write-Host "Outlook Reg: HKCU + HKLM PreviewHandlers registered (restart Outlook if open)"
    } else {
        Write-Host "Outlook Reg: HKCU registered (no admin). Restart Outlook if open."
        Write-Host "             If Classic Outlook still asks for a previewer, approve it once in an elevated shell:"
        Write-Host "             reg add `"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\PreviewHandlers`" /v `"$PreviewClsid`" /t REG_SZ /d `"FerricPDF Previewer`" /f"
    }
}
Write-Host "Shell Menu:  Combine, Make Searchable (OCR), Compress for Email (HKCU .pdf right-click)"
Write-Host "Models:      $modelCount files in $dstModels"
Write-Host "Start Menu:  $startMenu"
Write-Host "Association: Registered 'FerricPDF' for .pdf (Settings -> Default apps to make it default)"
