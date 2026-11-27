# Install, update or remove the Rust Loupe build for the current Windows user. Safe to rerun.
#
# Everything this writes is keyed by --name: the command %LOCALAPPDATA%\Programs\bin\NAME.cmd,
# the program directory %LOCALAPPDATA%\Programs\NAME\ and the Start-menu shortcut. The shortcut display
# file name is Loupe.lnk or Loupe (NAME).lnk, so uninstall remains keyed only by --name.
# Two names therefore never touch each other's files. There is no autostart entry, keybinding
# or system-wide write. PowerShell 5.1 and PowerShell 7+.
Set-StrictMode -Version 2.0
$ErrorActionPreference = 'Stop'

$script:Marker = 'Managed by loupe-rust (github.com/0xBreadguy/loupe)'
# Legacy Rust marker from before the rename to Loupe.
$script:LegacyRustMarker = 'Managed by t3-agents-rust (github.com/0xBreadguy/t3-agents)'
# The original Node.js installer's markers. They are accepted for the same upgrade path as
# install.sh, although the Node.js installer itself was Linux-only.
$script:OriginalMarkers = @(
    'Managed by loupe (github.com/0xBreadguy/loupe)',
    'Managed by t3-agents (github.com/0xBreadguy/t3-agents)',
    'Managed by omarchy-config/tools/loupe',
    'Managed by omarchy-config/tools/t3-agents'
)
$script:IsWindowsPlatform = [System.Environment]::OSVersion.Platform -eq [System.PlatformID]::Win32NT

function Write-OutLine([string]$Text) {
    [System.Console]::Out.WriteLine($Text)
}

function Write-ErrLine([string]$Text) {
    [System.Console]::Error.WriteLine($Text)
}

function Fail([string]$Message) {
    Write-ErrLine $Message
    exit 1
}

function Show-Usage {
    Write-OutLine @'
Usage: install.ps1 [--name NAME] [--title TITLE] [--binary PATH] [--add-path] [--uninstall]

  --name NAME      command, program directory, shortcut and window name (default: loupe)
  --title TITLE    display name in the --window title (default: Loupe, or
                   "Loupe (NAME)" for another name)
  --binary PATH    install a prebuilt loupe-term.exe instead of building one
  --add-path       add the per-user Programs\bin folder to the user PATH (off by default)
  --uninstall      remove what an install with this name wrote, and nothing else
'@
}

function Get-OptionValue([string[]]$Arguments, [int]$Index, [string]$Option) {
    if ($Index + 1 -ge $Arguments.Count) {
        Fail "$Option needs a value"
    }
    return $Arguments[$Index + 1]
}

function Test-OptionName([string]$Argument, [string]$Name) {
    return $Argument -ieq "-$Name" -or $Argument -ieq "--$Name"
}

function Get-InlineOptionValue([string]$Argument, [string]$Name) {
    foreach ($prefix in @("-$Name=", "--$Name=")) {
        if ($Argument.Length -gt $prefix.Length -and $Argument.Substring(0, $prefix.Length) -ieq $prefix) {
            return $Argument.Substring($prefix.Length)
        }
    }
    return $null
}

$Name = 'loupe'
$Title = ''
$Binary = ''
$Uninstall = $false
$AddPath = $false

for ($i = 0; $i -lt $args.Count; $i++) {
    $arg = [string]$args[$i]
    $inlineName = Get-InlineOptionValue $arg 'name'
    $inlineTitle = Get-InlineOptionValue $arg 'title'
    $inlineBinary = Get-InlineOptionValue $arg 'binary'
    if ($null -ne $inlineName) {
        $Name = $inlineName
    } elseif ($null -ne $inlineTitle) {
        $Title = $inlineTitle
    } elseif ($null -ne $inlineBinary) {
        $Binary = $inlineBinary
    } elseif (Test-OptionName $arg 'name') {
        $Name = Get-OptionValue $args $i '--name'
        $i++
    } elseif (Test-OptionName $arg 'title') {
        $Title = Get-OptionValue $args $i '--title'
        $i++
    } elseif (Test-OptionName $arg 'binary') {
        $Binary = Get-OptionValue $args $i '--binary'
        $i++
    } elseif (Test-OptionName $arg 'uninstall') {
        $Uninstall = $true
    } elseif (Test-OptionName $arg 'add-path') {
        $AddPath = $true
    } elseif ((Test-OptionName $arg 'help') -or $arg -ieq '-h') {
        Show-Usage
        exit 0
    } else {
        Fail "Unknown option '$arg'"
    }
}

function ConvertTo-NormalizedFolder([string]$Path) {
    if ([string]::IsNullOrWhiteSpace($Path)) {
        return ''
    }
    try {
        $full = [System.IO.Path]::GetFullPath($Path)
    } catch {
        return $Path.TrimEnd('\', '/')
    }
    return $full.TrimEnd('\', '/')
}

function Test-InsideFolder([string]$Path, [string]$Base) {
    $p = ConvertTo-NormalizedFolder $Path
    $b = ConvertTo-NormalizedFolder $Base
    if ($p -eq '' -or $b -eq '') {
        return $false
    }
    if ([string]::Equals($p, $b, [System.StringComparison]::OrdinalIgnoreCase)) {
        return $true
    }
    $separator = [System.IO.Path]::DirectorySeparatorChar
    return $p.StartsWith($b + $separator, [System.StringComparison]::OrdinalIgnoreCase)
}

# A stand-in USERPROFILE does not move LOCALAPPDATA or APPDATA. Mirrors install.sh's XDG
# guard: replacing only the profile variable in a trial run must never aim the installer at
# this account's real per-user folders.
$accountProfile = [System.Environment]::GetFolderPath([System.Environment+SpecialFolder]::UserProfile)
if ([string]::IsNullOrWhiteSpace($accountProfile) -and -not [string]::IsNullOrWhiteSpace($env:HOME)) {
    $accountProfile = $env:HOME
}
$userProfile = $env:USERPROFILE
if ([string]::IsNullOrWhiteSpace($userProfile)) {
    $userProfile = $accountProfile
}
if (-not [string]::IsNullOrWhiteSpace($accountProfile) -and
    (ConvertTo-NormalizedFolder $userProfile) -ine (ConvertTo-NormalizedFolder $accountProfile)) {
    foreach ($pair in @(
        @('LOCALAPPDATA', $env:LOCALAPPDATA),
        @('APPDATA', $env:APPDATA)
    )) {
        $variable = $pair[0]
        $folder = [string]$pair[1]
        if ((Test-InsideFolder $folder $accountProfile) -and -not (Test-InsideFolder $folder $userProfile)) {
            Fail "USERPROFILE is $userProfile, but $variable is $folder, inside this account's own profile. Unset $variable or point it under USERPROFILE, then run this again. Nothing was changed."
        }
    }
}

if ([string]::IsNullOrWhiteSpace($env:LOCALAPPDATA)) {
    if ([string]::IsNullOrWhiteSpace($userProfile)) {
        Fail 'LOCALAPPDATA is not set and no user profile is known.'
    }
    $localAppData = Join-Path (Join-Path $userProfile 'AppData') 'Local'
} else {
    $localAppData = $env:LOCALAPPDATA
}
if ([string]::IsNullOrWhiteSpace($env:APPDATA)) {
    if ([string]::IsNullOrWhiteSpace($userProfile)) {
        Fail 'APPDATA is not set and no user profile is known.'
    }
    $appData = Join-Path (Join-Path $userProfile 'AppData') 'Roaming'
} else {
    $appData = $env:APPDATA
}

if ($Name -notmatch '^[A-Za-z0-9][A-Za-z0-9._-]*$') {
    Fail "The installer needs a --name that is safe as a file name, got '$Name'."
}
if ([string]::IsNullOrWhiteSpace($Title)) {
    if ($Name -ieq 'loupe') {
        $Title = 'Loupe'
    } else {
        $Title = "Loupe ($Name)"
    }
}

$programsRoot = Join-Path $localAppData 'Programs'
$appDir = Join-Path $programsRoot $Name
$binDir = Join-Path $programsRoot 'bin'
# Join-Path in Windows PowerShell 5.1 takes one child at a time.
$shortcutDir = Join-Path (Join-Path (Join-Path (Join-Path $appData 'Microsoft') 'Windows') 'Start Menu') 'Programs'
$shortcutFileName = $(if ($Name -ieq 'loupe') { 'Loupe' } else { "Loupe ($Name)" })
$shortcutPath = Join-Path $shortcutDir "$shortcutFileName.lnk"
$launcherPath = Join-Path $binDir "$Name.cmd"
$programPath = Join-Path $appDir 'loupe-term.exe'
$windowScriptPath = Join-Path $appDir 'loupe-launch.ps1'
$installMarkerPath = Join-Path $appDir '.loupe-install'
# The program keeps its Insights cache in %LOCALAPPDATA%\<name>\cache (crates/core/src/cache_path.rs).
$cacheParent = Join-Path $localAppData $Name
$cacheDir = Join-Path $cacheParent 'cache'

function Test-ReparsePoint([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path)) {
        return $false
    }
    try {
        $item = Get-Item -LiteralPath $Path -Force -ErrorAction Stop
        return (($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0)
    } catch {
        return $false
    }
}

function Test-TextMarker([string]$Path, [string[]]$Needles) {
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf) -or (Test-ReparsePoint $Path)) {
        return $false
    }
    try {
        $text = [System.IO.File]::ReadAllText($Path)
    } catch {
        return $false
    }
    foreach ($needle in $Needles) {
        if ($text.IndexOf($needle, [System.StringComparison]::Ordinal) -ge 0) {
            return $true
        }
    }
    return $false
}

function Test-OwnMarker([string]$Path) {
    return Test-TextMarker $Path @($script:Marker, $script:LegacyRustMarker)
}

function Test-OriginalMarker([string]$Path) {
    return Test-TextMarker $Path $script:OriginalMarkers
}

function Test-ShortcutMarker([string]$Path, [bool]$OriginalToo) {
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf) -or (Test-ReparsePoint $Path)) {
        return $false
    }
    if (-not $script:IsWindowsPlatform) {
        # The installer is testable with PowerShell on Linux. There is no WScript.Shell COM
        # there, so the test fallback writes a text representation of the shortcut instead.
        $needles = @($script:Marker, $script:LegacyRustMarker)
        if ($OriginalToo) {
            $needles += $script:OriginalMarkers
        }
        return Test-TextMarker $Path $needles
    }
    $shell = $null
    try {
        $shell = New-Object -ComObject WScript.Shell
        $shortcut = $shell.CreateShortcut($Path)
        $description = [string]$shortcut.Description
        $needles = @($script:Marker, $script:LegacyRustMarker)
        if ($OriginalToo) {
            $needles += $script:OriginalMarkers
        }
        foreach ($needle in $needles) {
            if ($description.IndexOf($needle, [System.StringComparison]::Ordinal) -ge 0) {
                return $true
            }
        }
        return $false
    } catch {
        return $false
    } finally {
        if ($null -ne $shell) {
            try {
                [void][System.Runtime.InteropServices.Marshal]::ReleaseComObject($shell)
            } catch {
                [void]$_.Exception.Message
            }
        }
    }
}

function Write-TextFileAtomic([string]$Path, [string]$Content, [bool]$Utf8Bom) {
    $directory = Split-Path -Parent $Path
    $temporary = Join-Path $directory ('.' + [System.IO.Path]::GetFileName($Path) + '.' + [System.Guid]::NewGuid().ToString('N') + '.tmp')
    $encoding = New-Object System.Text.UTF8Encoding($Utf8Bom)
    try {
        [System.IO.File]::WriteAllText($temporary, $Content, $encoding)
        Move-Item -LiteralPath $temporary -Destination $Path -Force -ErrorAction Stop
    } finally {
        if (Test-Path -LiteralPath $temporary) {
            Remove-Item -LiteralPath $temporary -Force -ErrorAction SilentlyContinue
        }
    }
}

function ConvertTo-PowerShellLiteral([string]$Value) {
    return "'" + $Value.Replace("'", "''") + "'"
}

function ConvertTo-CmdValue([string]$Value) {
    # Percent expansion happens even inside quotes in cmd.exe, so double literal percent signs.
    return $Value.Replace('%', '%%')
}

function ConvertTo-CmdEchoText([string]$Value) {
    $escaped = ConvertTo-CmdValue $Value
    $escaped = $escaped -replace '([\^&<>\|\(\)])', '^$1'
    return $escaped
}

function Remove-LoupeCache {
    # Windows equivalent of install.sh's scoped cache cleanup. The persistent lock file is
    # never unlinked; only an idle, marked Loupe database and its SQLite sidecars are removed.
    $owner = Join-Path $cacheDir 'insights.owner'
    $lock = Join-Path $cacheDir 'insights.lock'
    $database = Join-Path $cacheDir 'insights.sqlite3'
    if ((Test-ReparsePoint $localAppData) -or (Test-ReparsePoint $cacheParent) -or (Test-ReparsePoint $cacheDir)) {
        Write-ErrLine "Leaving cache at ${cacheDir}: its directory is a symbolic link."
        return
    }
    if (-not (Test-Path -LiteralPath $cacheDir -PathType Container) -or
        -not (Test-Path -LiteralPath $owner -PathType Leaf) -or (Test-ReparsePoint $owner)) {
        return
    }
    $ownerText = ''
    try {
        $ownerText = [System.IO.File]::ReadAllText($owner).Trim()
    } catch {
        return
    }
    if ($ownerText -ne 'loupe insights cache v1' -and $ownerText -ne 't3-agents insights cache v1') {
        return
    }
    # Hold the lock file open with no sharing until the files are gone, as install.sh holds its
    # flock: a program starting meanwhile cannot open the lock, so it reads without the cache.
    $lockStream = $null
    if ((Test-Path -LiteralPath $lock -PathType Leaf) -and -not (Test-ReparsePoint $lock)) {
        try {
            $lockStream = New-Object System.IO.FileStream($lock, [System.IO.FileMode]::Open, [System.IO.FileAccess]::ReadWrite, [System.IO.FileShare]::None)
        } catch {
            Write-ErrLine "Leaving cache at ${cacheDir}: it is in use or cannot be locked; remove it after closing the program."
            return
        }
    }
    try {
    $owned = $false
    if ((Test-Path -LiteralPath $database -PathType Leaf) -and -not (Test-ReparsePoint $database)) {
        try {
            $bytes = New-Object byte[] 72
            $stream = New-Object System.IO.FileStream($database, [System.IO.FileMode]::Open, [System.IO.FileAccess]::Read, [System.IO.FileShare]::None)
            try {
                $read = $stream.Read($bytes, 0, $bytes.Length)
            } finally {
                $stream.Close()
            }
            $header = [System.Text.Encoding]::ASCII.GetString($bytes, 0, 16)
            $application = [System.Text.Encoding]::ASCII.GetString($bytes, 68, 4)
            $owned = ($read -eq 72 -and $header -eq "SQLite format 3`0" -and ($application -eq 'LPIC' -or $application -eq 'TSAC'))
        } catch {
            $owned = $false
        }
    }
    if (-not $owned) {
        Write-ErrLine "Leaving cache at ${cacheDir}: the database is missing or is not owned by Loupe."
        return
    }
    foreach ($path in @($database, "$database-wal", "$database-shm", "$database-journal")) {
        if ((Test-Path -LiteralPath $path -PathType Leaf) -and -not (Test-ReparsePoint $path)) {
            Remove-Item -LiteralPath $path -Force
            Write-OutLine "Removed $path"
            $script:RemovedAnything = $true
        }
    }
    Remove-Item -LiteralPath $owner -Force
    } finally {
        if ($lockStream) { $lockStream.Close() }
    }
}

function Test-PathContainsFolder([string]$PathValue, [string]$Folder) {
    $wanted = ConvertTo-NormalizedFolder ([System.Environment]::ExpandEnvironmentVariables($Folder))
    foreach ($entry in ($PathValue -split ';')) {
        if ([string]::IsNullOrWhiteSpace($entry)) {
            continue
        }
        $expanded = [System.Environment]::ExpandEnvironmentVariables($entry)
        if ((ConvertTo-NormalizedFolder $expanded) -ieq $wanted) {
            return $true
        }
    }
    return $false
}

function Update-UserPathIfMissing {
    if (Test-PathContainsFolder $env:PATH $binDir) {
        return
    }
    $userPath = [System.Environment]::GetEnvironmentVariable('Path', 'User')
    if ($null -eq $userPath) {
        $userPath = ''
    }
    if (Test-PathContainsFolder $userPath $binDir) {
        return
    }
    if (-not $script:IsWindowsPlatform) {
        Fail '--add-path can only change the user PATH on Windows.'
    }
    $separator = ''
    if ($userPath.Length -gt 0 -and -not $userPath.EndsWith(';')) {
        $separator = ';'
    }
    [System.Environment]::SetEnvironmentVariable('Path', $userPath + $separator + $binDir, 'User')
    Write-OutLine "Added $binDir to your user PATH. Open a new terminal before running $Name."
}

$script:RemovedAnything = $false

if ($Uninstall) {
    Remove-LoupeCache
    foreach ($path in @($launcherPath, $shortcutPath)) {
        if (-not (Test-Path -LiteralPath $path)) {
            continue
        }
        $owned = $false
        if ($path -eq $launcherPath) {
            $owned = Test-OwnMarker $path
        } else {
            $owned = Test-ShortcutMarker $path $false
        }
        if ($owned) {
            Remove-Item -LiteralPath $path -Force
            Write-OutLine "Removed $path"
            $script:RemovedAnything = $true
        } else {
            Write-ErrLine "Leaving ${path}: it was not created by this installer."
        }
    }
    if (Test-Path -LiteralPath $appDir) {
        if ((Test-Path -LiteralPath $appDir -PathType Container) -and -not (Test-ReparsePoint $appDir) -and (Test-OwnMarker $installMarkerPath)) {
            Remove-Item -LiteralPath $appDir -Recurse -Force
            Write-OutLine "Removed $appDir"
            $script:RemovedAnything = $true
        } else {
            Write-ErrLine "Leaving ${appDir}: it was not created by this installer."
        }
    }
    if ($script:RemovedAnything) {
        Write-OutLine "Removed $Title."
    } else {
        Write-OutLine "Nothing to remove for $Name."
    }
    exit 0
}

# Prerequisites, before anything is copied.
if (-not [string]::IsNullOrWhiteSpace($Binary)) {
    if (-not (Test-Path -LiteralPath $Binary -PathType Leaf)) {
        Fail "The file given to --binary is not a file: $Binary"
    }
} else {
    $cargoCommand = Get-Command cargo -ErrorAction SilentlyContinue
    if ($null -eq $cargoCommand) {
        Write-ErrLine 'cargo is required to build loupe-term (install Rust from https://rustup.rs, or pass --binary PATH).'
        exit 1
    }
}

foreach ($path in @($launcherPath, $shortcutPath)) {
    if (Test-Path -LiteralPath $path) {
        if ($path -eq $launcherPath) {
            $owned = (Test-OwnMarker $path) -or (Test-OriginalMarker $path)
        } else {
            $owned = (Test-ShortcutMarker $path $false) -or (Test-ShortcutMarker $path $true)
        }
        if (-not $owned) {
            Fail "Refusing to overwrite existing file: $path"
        }
    }
}

# An existing program directory may be this installer's or empty. Anything else is not ours
# to delete. There was no supported Windows Node.js install to upgrade, but accepting the
# original markers costs nothing and keeps the rules parallel to install.sh.
if (Test-ReparsePoint $appDir) {
    Fail "Refusing to overwrite symbolic link: $appDir"
}
if (Test-Path -LiteralPath $appDir) {
    if (-not (Test-Path -LiteralPath $appDir -PathType Container)) {
        Fail "Refusing to overwrite existing path: $appDir"
    }
    if (Test-OwnMarker $installMarkerPath) {
        # Ours: the rerun path.
    } elseif ((Test-OriginalMarker $launcherPath) -or (Test-ShortcutMarker $shortcutPath $true)) {
        # The original installer's: upgraded below.
    } elseif (@(Get-ChildItem -LiteralPath $appDir -Force).Count -eq 0) {
        # Empty.
    } else {
        Write-ErrLine "Refusing to overwrite existing directory: $appDir"
        Write-ErrLine 'It has no marker from this installer or the Node.js installer; remove it yourself if it is a Loupe install.'
        exit 1
    }
}

# The build, unless a prebuilt binary was given.
if ([string]::IsNullOrWhiteSpace($Binary)) {
    if ([string]::IsNullOrWhiteSpace($env:CARGO_TARGET_DIR)) {
        $env:CARGO_TARGET_DIR = Join-Path (Join-Path $localAppData 'loupe-build') 'target'
    }
    Write-ErrLine 'Building loupe-term (release)...'
    $sourceDir = Split-Path -Parent $MyInvocation.MyCommand.Path
    Push-Location $sourceDir
    try {
        & $cargoCommand.Source build --release --locked -p loupe-term
        if ($LASTEXITCODE -ne 0) {
            exit $LASTEXITCODE
        }
    } finally {
        Pop-Location
    }
    $targetDir = $env:CARGO_TARGET_DIR
    if (-not [System.IO.Path]::IsPathRooted($targetDir)) {
        $targetDir = Join-Path $sourceDir $targetDir
    }
    $Binary = Join-Path (Join-Path $targetDir 'release') 'loupe-term.exe'
    if (-not (Test-Path -LiteralPath $Binary -PathType Leaf)) {
        Fail "The build did not produce $Binary."
    }
}

New-Item -ItemType Directory -Force -Path $binDir | Out-Null
New-Item -ItemType Directory -Force -Path $shortcutDir | Out-Null
# Recreate the program directory, so an upgrade leaves no stale files behind.
if (Test-Path -LiteralPath $appDir) {
    Remove-Item -LiteralPath $appDir -Recurse -Force
}
New-Item -ItemType Directory -Force -Path $appDir | Out-Null

$programTemporary = Join-Path $appDir ('.loupe-term.' + [System.Guid]::NewGuid().ToString('N') + '.tmp')
try {
    Copy-Item -LiteralPath $Binary -Destination $programTemporary -Force -ErrorAction Stop
    Move-Item -LiteralPath $programTemporary -Destination $programPath -Force -ErrorAction Stop
} finally {
    if (Test-Path -LiteralPath $programTemporary) {
        Remove-Item -LiteralPath $programTemporary -Force -ErrorAction SilentlyContinue
    }
}
Write-TextFileAtomic $installMarkerPath ($script:Marker + [System.Environment]::NewLine) $false

# The JSON another program can show when the program is gone; valid JSON whatever --title was.
$statusError = "loupe-term not found. Rerun the $Title installer."
$statusErrorJson = $statusError.Replace('\', '\\').Replace('"', '\"') -replace "`r?`n", ' ' -replace "`t", ' '
$missingMessage = "$Name`: loupe-term not found (it was at $programPath at install time). Rerun the $Title installer."

# cmd.exe reparses metacharacters in %* instead of preserving the caller's quoting, so the
# launcher never forwards %*. It serializes arguments into process environment variables with
# delayed expansion, and the PowerShell launcher reconstructs and quotes them for CreateProcess.
$launcherTemplate = @'
@echo off
rem __MARKER__
setlocal EnableDelayedExpansion
set "LOUPE_INSTALL_NAME=__NAME_CMD__"
set "WINDOW_SCRIPT=__WINDOW_SCRIPT_CMD__"
set "LOUPE_ARG_COUNT=0"
:collect_args
set "LOUPE_CURRENT=%~1"
if not defined LOUPE_CURRENT goto args_done
set "LOUPE_ARG_!LOUPE_ARG_COUNT!=x!LOUPE_CURRENT!"
set /a LOUPE_ARG_COUNT+=1
shift
goto collect_args
:args_done
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%WINDOW_SCRIPT%"
exit /b %ERRORLEVEL%
'@
$launcher = $launcherTemplate.Replace('__MARKER__', $script:Marker)
$launcher = $launcher.Replace('__NAME_CMD__', (ConvertTo-CmdValue $Name))
$launcher = $launcher.Replace('__WINDOW_SCRIPT_CMD__', (ConvertTo-CmdValue $windowScriptPath))
$launcher = $launcher -replace "`r?`n", "`r`n"
Write-TextFileAtomic $launcherPath ($launcher + "`r`n") $false

# Windows Terminal's -w/--window option names a window; if no window exists with that id,
# a new one is created, and a later command with the same id is sent to the existing window.
# Source: https://learn.microsoft.com/en-us/windows/terminal/command-line-arguments
$windowTemplate = @'
# __MARKER__
Set-StrictMode -Version 2.0
$ErrorActionPreference = 'Stop'
$Name = '__NAME_LITERAL__'
$Title = '__TITLE_LITERAL__'
$Program = '__PROGRAM_LITERAL__'
$MissingMessage = '__MISSING_LITERAL__'
$StatusErrorJson = '__STATUS_JSON_LITERAL__'

function Quote-ProcessArgument([string]$Value) {
    if ($Value.Length -ne 0 -and $Value -notmatch '[\s";]') { return $Value }
    $builder = New-Object System.Text.StringBuilder
    [void]$builder.Append('"')
    $backslashes = 0
    foreach ($char in $Value.ToCharArray()) {
        if ($char -eq '\') {
            $backslashes++
            continue
        }
        if ($char -eq '"') {
            [void]$builder.Append('\', ($backslashes * 2 + 1))
            [void]$builder.Append('"')
        } else {
            if ($backslashes -gt 0) { [void]$builder.Append('\', $backslashes) }
            [void]$builder.Append($char)
        }
        $backslashes = 0
    }
    [void]$builder.Append('\', ($backslashes * 2))
    [void]$builder.Append('"')
    return $builder.ToString()
}

function Join-ProcessArguments([string[]]$Values) {
    $quoted = @()
    foreach ($value in $Values) { $quoted += Quote-ProcessArgument $value }
    return ($quoted -join ' ')
}

function Get-LaunchedArguments {
    $countText = [System.Environment]::GetEnvironmentVariable('LOUPE_ARG_COUNT', 'Process')
    $count = 0
    if (-not [int]::TryParse($countText, [ref]$count)) {
        [System.Console]::Error.WriteLine("$Name`: internal launcher error: bad LOUPE_ARG_COUNT")
        exit 2
    }
    $values = @()
    for ($i = 0; $i -lt $count; $i++) {
        $encoded = [System.Environment]::GetEnvironmentVariable("LOUPE_ARG_$i", 'Process')
        if ($null -eq $encoded -or -not $encoded.StartsWith('x', [System.StringComparison]::Ordinal)) {
            [System.Console]::Error.WriteLine("$Name`: internal launcher error: missing argument $i")
            exit 2
        }
        $values += $encoded.Substring(1)
    }
    return $values
}

function Invoke-InCurrentConsole([string[]]$Values) {
    $startInfo = New-Object System.Diagnostics.ProcessStartInfo
    $startInfo.FileName = $Program
    $startInfo.Arguments = Join-ProcessArguments $Values
    $startInfo.UseShellExecute = $false
    try {
        $process = [System.Diagnostics.Process]::Start($startInfo)
    } catch {
        [System.Console]::Error.WriteLine("$Name`: could not start loupe-term: $($_.Exception.Message)")
        exit 1
    }
    $process.WaitForExit()
    exit $process.ExitCode
}

$rest = @(Get-LaunchedArguments)
if (-not (Test-Path -LiteralPath $Program -PathType Leaf)) {
    [System.Console]::Error.WriteLine($MissingMessage)
    if (@($rest) -contains '--status') {
        [System.Console]::Out.WriteLine('{"v":1,"running":0,"waiting":0,"failed":0,"agents":[],"error":"' + $StatusErrorJson + '"}')
    }
    exit 127
}

$window = $false
if ($rest.Count -gt 0 -and $rest[0] -eq '--window') {
    $window = $true
    if ($rest.Count -gt 1) {
        $rest = @($rest[1..($rest.Count - 1)])
    } else {
        $rest = @()
    }
}
if (-not $window) {
    Invoke-InCurrentConsole $rest
}

$wt = Get-Command wt.exe -ErrorAction SilentlyContinue
if ($null -ne $wt) {
    $wtArguments = @('-w', $Name, 'new-tab', '--title', $Title, $Program) + $rest
    $wtArgumentLine = Join-ProcessArguments $wtArguments
    try {
        Start-Process -FilePath $wt.Source -ArgumentList $wtArgumentLine -ErrorAction Stop
        exit 0
    } catch {
    }
}
try {
    $argumentLine = Join-ProcessArguments $rest
    if ([string]::IsNullOrWhiteSpace($argumentLine)) {
        Start-Process -FilePath $Program -ErrorAction Stop
    } else {
        Start-Process -FilePath $Program -ArgumentList $argumentLine -ErrorAction Stop
    }
    exit 0
} catch {
    [System.Console]::Error.WriteLine("$Name --window could not open Windows Terminal or a console window: $($_.Exception.Message)")
    exit 1
}
'@
$windowScript = $windowTemplate.Replace('__MARKER__', $script:Marker)
$windowScript = $windowScript.Replace('__NAME_LITERAL__', $Name.Replace("'", "''"))
$windowScript = $windowScript.Replace('__TITLE_LITERAL__', $Title.Replace("'", "''"))
$windowScript = $windowScript.Replace('__PROGRAM_LITERAL__', $programPath.Replace("'", "''"))
$windowScript = $windowScript.Replace('__MISSING_LITERAL__', $missingMessage.Replace("'", "''"))
$windowScript = $windowScript.Replace('__STATUS_JSON_LITERAL__', $statusErrorJson.Replace("'", "''"))
$windowScript = $windowScript -replace "`r?`n", "`r`n"
Write-TextFileAtomic $windowScriptPath ($windowScript + "`r`n") $true

if ($script:IsWindowsPlatform) {
    $temporaryShortcut = Join-Path $shortcutDir ('.' + $Name + '.' + [System.Guid]::NewGuid().ToString('N') + '.lnk')
    $shell = $null
    try {
        $shell = New-Object -ComObject WScript.Shell
        $shortcut = $shell.CreateShortcut($temporaryShortcut)
        $shortcut.TargetPath = $launcherPath
        $shortcut.Arguments = '--window'
        $shortcut.WorkingDirectory = $userProfile
        $shortcut.IconLocation = "$programPath,0"
        $shortcut.Description = $script:Marker
        $shortcut.Save()
        Move-Item -LiteralPath $temporaryShortcut -Destination $shortcutPath -Force -ErrorAction Stop
    } finally {
        if ($null -ne $shell) {
            try {
                [void][System.Runtime.InteropServices.Marshal]::ReleaseComObject($shell)
            } catch {
                [void]$_.Exception.Message
            }
        }
        if (Test-Path -LiteralPath $temporaryShortcut) {
            Remove-Item -LiteralPath $temporaryShortcut -Force -ErrorAction SilentlyContinue
        }
    }
} else {
    # Test-only representation for PowerShell on Linux. Real Windows installs write a binary
    # .lnk through WScript.Shell above.
    $shortcutText = @(
        "# $script:Marker",
        "TargetPath=$launcherPath",
        'Arguments=--window',
        "WorkingDirectory=$userProfile",
        "IconLocation=$programPath,0"
    ) -join "`n"
    Write-TextFileAtomic $shortcutPath ($shortcutText + "`n") $false
}

if ($AddPath) {
    Update-UserPathIfMissing
}
Write-OutLine "Installed $Title. Run $Name or $Name --window."
if (-not (Test-PathContainsFolder $env:PATH $binDir) -and -not $AddPath) {
    $commandPath = $launcherPath
    Write-OutLine "Note: $binDir is not on your PATH, so run $commandPath or add that folder to PATH."
}
