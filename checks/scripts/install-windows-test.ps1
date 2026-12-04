# Sandbox test for install.ps1. Runs the installer in temporary per-user folders with
# USERPROFILE, LOCALAPPDATA, APPDATA and T3CODE_HOME all pointed at scratch. Nothing here
# touches a real install or T3 Code data. PowerShell 5.1 and 7+.
Set-StrictMode -Version 2.0
$ErrorActionPreference = 'Stop'

$script:Root = Split-Path -Parent (Split-Path -Parent (Split-Path -Parent $MyInvocation.MyCommand.Path))
$script:Installer = Join-Path $script:Root 'install.ps1'
$script:Failures = 0
$script:Cases = 0

function Check([string]$Label, [bool]$Condition, [string]$Detail) {
    $script:Cases++
    if (-not $Condition) {
        $script:Failures++
        Write-ErrLine "FAIL $Label`: $Detail"
    }
}

function Write-ErrLine([string]$Text) {
    [System.Console]::Error.WriteLine($Text)
}

function Write-OutLine([string]$Text) {
    [System.Console]::Out.WriteLine($Text)
}

function Read-Text([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        return $null
    }
    return [System.IO.File]::ReadAllText($Path)
}

$shellExe = ''
try {
    $shellExe = (Get-Process -Id $PID -ErrorAction Stop).Path
} catch {
    [void]$_.Exception.Message
}
if ([string]::IsNullOrWhiteSpace($shellExe)) {
    if ($PSVersionTable.PSEdition -eq 'Core') {
        $shellExe = Join-Path $PSHOME 'pwsh'
        if ($env:OS -eq 'Windows_NT') {
            $shellExe += '.exe'
        }
    } else {
        $shellExe = 'powershell.exe'
    }
}

$base = Join-Path ([System.IO.Path]::GetTempPath()) ('loupe-install-windows-test-' + $PID)
if (Test-Path -LiteralPath $base) {
    Write-ErrLine "Temporary test folder already exists; not touching it: $base"
    exit 1
}
New-Item -ItemType Directory -Force -Path $base | Out-Null

$savedEnv = @{}
foreach ($name in @('USERPROFILE', 'LOCALAPPDATA', 'APPDATA', 'T3CODE_HOME', 'CARGO_TARGET_DIR')) {
    $savedEnv[$name] = [System.Environment]::GetEnvironmentVariable($name, 'Process')
}

function Set-CaseEnvironment([string]$Case) {
    $caseDir = Join-Path $base $Case
    $profileDir = Join-Path $caseDir 'profile'
    New-Item -ItemType Directory -Force -Path (Join-Path (Join-Path (Join-Path $profileDir 'AppData') 'Local') 'x') | Out-Null
    Remove-Item -LiteralPath (Join-Path (Join-Path (Join-Path $profileDir 'AppData') 'Local') 'x') -Force
    New-Item -ItemType Directory -Force -Path (Join-Path (Join-Path (Join-Path $profileDir 'AppData') 'Roaming') 'x') | Out-Null
    Remove-Item -LiteralPath (Join-Path (Join-Path (Join-Path $profileDir 'AppData') 'Roaming') 'x') -Force
    New-Item -ItemType Directory -Force -Path (Join-Path $caseDir 'input') | Out-Null
    New-Item -ItemType Directory -Force -Path (Join-Path $caseDir 't3-home') | Out-Null
    $env:USERPROFILE = $profileDir
    $env:LOCALAPPDATA = Join-Path (Join-Path $profileDir 'AppData') 'Local'
    $env:APPDATA = Join-Path (Join-Path $profileDir 'AppData') 'Roaming'
    $env:T3CODE_HOME = Join-Path $caseDir 't3-home'
    Remove-Item Env:\CARGO_TARGET_DIR -ErrorAction SilentlyContinue
    return $caseDir
}

function Invoke-Installer([string]$Case, [string[]]$Arguments) {
    $caseDir = Join-Path $base $Case
    $stdout = Join-Path $caseDir 'stdout.txt'
    $stderr = Join-Path $caseDir 'stderr.txt'
    & $shellExe -NoProfile -File $script:Installer @Arguments > $stdout 2> $stderr
    $code = $LASTEXITCODE
    # Windows PowerShell writes CRLF where PowerShell on Linux writes LF; compare lines, not endings.
    return [PSCustomObject]@{
        Exit = $code
        Stdout = ([string](Read-Text $stdout)) -replace "`r`n", "`n"
        Stderr = ([string](Read-Text $stderr)) -replace "`r`n", "`n"
    }
}

function Write-StandInBinary([string]$Case) {
    $caseDir = Join-Path $base $Case
    $binary = Join-Path (Join-Path $caseDir 'input') 'loupe-term.exe'
    [System.IO.File]::WriteAllText($binary, "stand-in`n")
    return $binary
}

function RelativeFiles([string]$RootPath) {
    if (-not (Test-Path -LiteralPath $RootPath)) {
        return @()
    }
    $files = @(Get-ChildItem -LiteralPath $RootPath -Recurse -File -Force)
    $out = @()
    foreach ($file in $files) {
        $relative = ($file.FullName.Substring($RootPath.Length).TrimStart('\', '/')) -replace '\\', '/'
        # PowerShell itself keeps a startup cache under LOCALAPPDATA, and the installer runs in a
        # PowerShell whose LOCALAPPDATA is this scratch profile. That one file is not the installer's.
        if ($relative -like 'AppData/Local/Microsoft/PowerShell/StartupProfileData-*') {
            continue
        }
        $out += $relative
    }
    return @($out | Sort-Object)
}

function TreeText([string]$RootPath) {
    return (RelativeFiles $RootPath) -join "`n"
}

function ParserErrors([string]$Path) {
    $tokens = $null
    $errors = $null
    [System.Management.Automation.Language.Parser]::ParseFile($Path, [ref]$tokens, [ref]$errors) | Out-Null
    return @($errors)
}

try {
    # Install, reinstall and inspect the exact file tree.
    Set-CaseEnvironment 'install' | Out-Null
    $binary = Write-StandInBinary 'install'
    $first = Invoke-Installer 'install' @('--binary', $binary)
    $caseDir = Join-Path $base 'install'
    $profileDir = Join-Path $caseDir 'profile'
    $local = Join-Path (Join-Path $profileDir 'AppData') 'Local'
    $bin = Join-Path (Join-Path $local 'Programs') 'bin'
    Check 'first install exit' ($first.Exit -eq 0) "exit $($first.Exit); stderr $($first.Stderr)"
    Check 'first install stderr empty' ($first.Stderr -eq '') $first.Stderr
    Check 'first install output' ($first.Stdout -eq "Installed Loupe. Run loupe or loupe --window.`nNote: $bin is not on your PATH, so run $(Join-Path $bin 'loupe.cmd') or add that folder to PATH.`n") $first.Stdout
    $expectedTree = @(
        'AppData/Local/Programs/bin/loupe.cmd',
        'AppData/Local/Programs/loupe/.loupe-install',
        'AppData/Local/Programs/loupe/loupe-launch.ps1',
        'AppData/Local/Programs/loupe/loupe-term.exe',
        'AppData/Roaming/Microsoft/Windows/Start Menu/Programs/Loupe.lnk'
    ) -join "`n"
    Check 'first install file tree' ((TreeText $profileDir) -eq $expectedTree) (TreeText $profileDir)
    $marker = Join-Path (Join-Path (Join-Path $local 'Programs') 'loupe') '.loupe-install'
    Check 'program marker' ((Read-Text $marker) -match 'Managed by loupe-rust') (Read-Text $marker)
    $launcher = Join-Path $bin 'loupe.cmd'
    Check 'launcher marker' ((Read-Text $launcher) -match 'Managed by loupe-rust') (Read-Text $launcher)
    Check 'launcher does not reparse percent-star' ((Read-Text $launcher).IndexOf('%*', [System.StringComparison]::Ordinal) -lt 0) (Read-Text $launcher)
    Check 'launcher serializes arguments' ((Read-Text $launcher).IndexOf('LOUPE_ARG_COUNT', [System.StringComparison]::Ordinal) -ge 0) (Read-Text $launcher)
    $windowScript = Join-Path (Join-Path (Join-Path $local 'Programs') 'loupe') 'loupe-launch.ps1'
    Check 'window helper parses' (@(ParserErrors $windowScript).Count -eq 0) ((ParserErrors $windowScript) | Out-String)
    Check 'window helper uses named Windows Terminal window' ((Read-Text $windowScript).IndexOf("'-w'", [System.StringComparison]::Ordinal) -ge 0 -and (Read-Text $windowScript).IndexOf("'new-tab'", [System.StringComparison]::Ordinal) -ge 0) (Read-Text $windowScript)
    Check 'launcher helper missing status JSON' ((Read-Text $windowScript).IndexOf('"agents":[]', [System.StringComparison]::Ordinal) -ge 0) (Read-Text $windowScript)
    Check 'launcher helper uses CreateProcess quoting' ((Read-Text $windowScript).IndexOf('System.Diagnostics.ProcessStartInfo', [System.StringComparison]::Ordinal) -ge 0) (Read-Text $windowScript)

    $beforeTree = TreeText $profileDir
    $second = Invoke-Installer 'install' @('--binary', $binary)
    Check 'reinstall exit' ($second.Exit -eq 0) "exit $($second.Exit); stderr $($second.Stderr)"
    Check 'reinstall tree shape' ((TreeText $profileDir) -eq $beforeTree) (TreeText $profileDir)

    # A second name sits beside the first and is removed without touching it.
    $named = Invoke-Installer 'install' @('--name', 'loupe-next', '--binary', $binary)
    Check 'named install exit' ($named.Exit -eq 0) "exit $($named.Exit); stderr $($named.Stderr)"
    Check 'named command exists' (Test-Path -LiteralPath (Join-Path $bin 'loupe-next.cmd') -PathType Leaf) 'missing loupe-next.cmd'
    Check 'named shortcut exists' (Test-Path -LiteralPath (Join-Path (Join-Path (Join-Path (Join-Path $env:APPDATA 'Microsoft') 'Windows') 'Start Menu') 'Programs\Loupe (loupe-next).lnk') -PathType Leaf) 'missing Loupe (loupe-next).lnk on Linux path separator test'
    $namedHelper = Join-Path (Join-Path (Join-Path $local 'Programs') 'loupe-next') 'loupe-launch.ps1'
    Check 'named window title' ((Read-Text $namedHelper).IndexOf("`$Title = 'Loupe (loupe-next)'", [System.StringComparison]::Ordinal) -ge 0) (Read-Text $namedHelper)
    $removeNext = Invoke-Installer 'install' @('--name', 'loupe-next', '--uninstall')
    Check 'named uninstall exit' ($removeNext.Exit -eq 0) "exit $($removeNext.Exit); stderr $($removeNext.Stderr)"
    Check 'named uninstall output' ($removeNext.Stdout.EndsWith("Removed Loupe (loupe-next).`n")) $removeNext.Stdout
    Check 'named uninstall removes its command' (-not (Test-Path -LiteralPath (Join-Path $bin 'loupe-next.cmd'))) 'loupe-next.cmd remains'
    Check 'named uninstall leaves default program' (Test-Path -LiteralPath (Join-Path (Join-Path (Join-Path $local 'Programs') 'loupe') 'loupe-term.exe') -PathType Leaf) 'default program missing'

    $remove = Invoke-Installer 'install' @('--uninstall')
    Check 'uninstall exit' ($remove.Exit -eq 0) "exit $($remove.Exit); stderr $($remove.Stderr)"
    Check 'uninstall output' ($remove.Stdout.EndsWith("Removed Loupe.`n")) $remove.Stdout
    Check 'uninstall leaves no installed files' ((TreeText $profileDir) -eq '') (TreeText $profileDir)
    $again = Invoke-Installer 'install' @('--uninstall')
    Check 'uninstall rerun output' ($again.Stdout -eq "Nothing to remove for loupe.`n") $again.Stdout

    # Uninstall removes an idle Loupe Insights cache from %LOCALAPPDATA%\<name>\cache, where the
    # program keeps it, and leaves the lock file, as install.sh does. A held lock leaves it all.
    Set-CaseEnvironment 'cache' | Out-Null
    $cacheBinary = Write-StandInBinary 'cache'
    $cacheInstall = Invoke-Installer 'cache' @('--binary', $cacheBinary)
    Check 'cache case install' ($cacheInstall.Exit -eq 0) $cacheInstall.Stderr
    $cacheDir = Join-Path (Join-Path $env:LOCALAPPDATA 'loupe') 'cache'
    New-Item -ItemType Directory -Force -Path $cacheDir | Out-Null
    $header = New-Object byte[] 100
    [System.Text.Encoding]::ASCII.GetBytes("SQLite format 3`0").CopyTo($header, 0)
    [System.Text.Encoding]::ASCII.GetBytes('LPIC').CopyTo($header, 68)
    $cacheDb = Join-Path $cacheDir 'insights.sqlite3'
    [System.IO.File]::WriteAllBytes($cacheDb, $header)
    [System.IO.File]::WriteAllText("$cacheDb-wal", '')
    [System.IO.File]::WriteAllText((Join-Path $cacheDir 'insights.owner'), "loupe insights cache v1`n")
    $cacheLock = Join-Path $cacheDir 'insights.lock'
    [System.IO.File]::WriteAllText($cacheLock, '')
    $held = New-Object System.IO.FileStream($cacheLock, [System.IO.FileMode]::Open, [System.IO.FileAccess]::ReadWrite, [System.IO.FileShare]::None)
    try {
        $busy = Invoke-Installer 'cache' @('--uninstall')
    } finally {
        $held.Close()
    }
    Check 'cache in use is left' ((Test-Path -LiteralPath $cacheDb) -and $busy.Stderr.Contains('in use')) "stderr $($busy.Stderr)"
    $cacheInstall = Invoke-Installer 'cache' @('--binary', $cacheBinary)
    $idle = Invoke-Installer 'cache' @('--uninstall')
    Check 'idle cache uninstall exit' ($idle.Exit -eq 0) "exit $($idle.Exit); stderr $($idle.Stderr)"
    Check 'idle cache removed' (-not (Test-Path -LiteralPath $cacheDb) -and -not (Test-Path -LiteralPath "$cacheDb-wal") -and -not (Test-Path -LiteralPath (Join-Path $cacheDir 'insights.owner'))) (TreeText $cacheDir)
    Check 'cache lock kept' (Test-Path -LiteralPath $cacheLock -PathType Leaf) 'insights.lock removed'

    # Foreign files and directories are refused, never overwritten.
    Set-CaseEnvironment 'foreign' | Out-Null
    $foreignBinary = Write-StandInBinary 'foreign'
    $foreignCase = Join-Path $base 'foreign'
    $foreignProfile = Join-Path $foreignCase 'profile'
    $foreignBin = Join-Path (Join-Path (Join-Path (Join-Path $foreignProfile 'AppData') 'Local') 'Programs') 'bin'
    New-Item -ItemType Directory -Force -Path $foreignBin | Out-Null
    $foreignCommand = Join-Path $foreignBin 'loupe.cmd'
    [System.IO.File]::WriteAllText($foreignCommand, "foreign`n")
    $refused = Invoke-Installer 'foreign' @('--binary', $foreignBinary)
    Check 'foreign command refusal exit' ($refused.Exit -eq 1) "exit $($refused.Exit)"
    Check 'foreign command refusal message' ($refused.Stderr.IndexOf('Refusing to overwrite existing file:', [System.StringComparison]::Ordinal) -ge 0) $refused.Stderr
    Check 'foreign command untouched' ((Read-Text $foreignCommand) -eq "foreign`n") (Read-Text $foreignCommand)

    Set-CaseEnvironment 'foreign-app' | Out-Null
    $foreignAppBinary = Write-StandInBinary 'foreign-app'
    $foreignAppCase = Join-Path $base 'foreign-app'
    $foreignApp = Join-Path (Join-Path (Join-Path (Join-Path (Join-Path $foreignAppCase 'profile') 'AppData') 'Local') 'Programs') 'loupe'
    New-Item -ItemType Directory -Force -Path $foreignApp | Out-Null
    [System.IO.File]::WriteAllText((Join-Path $foreignApp 'keep.txt'), "keep`n")
    $refusedApp = Invoke-Installer 'foreign-app' @('--binary', $foreignAppBinary)
    Check 'foreign program directory refusal exit' ($refusedApp.Exit -eq 1) "exit $($refusedApp.Exit)"
    Check 'foreign program directory kept' ((Read-Text (Join-Path $foreignApp 'keep.txt')) -eq "keep`n") (Read-Text (Join-Path $foreignApp 'keep.txt'))

    # Prerequisite failures write nothing.
    Set-CaseEnvironment 'bad-binary' | Out-Null
    $missing = Invoke-Installer 'bad-binary' @('--binary', (Join-Path $base 'no-such-binary'))
    Check 'missing binary exit' ($missing.Exit -eq 1) "exit $($missing.Exit)"
    Check 'missing binary writes nothing' ((TreeText (Join-Path (Join-Path $base 'bad-binary') 'profile')) -eq '') (TreeText (Join-Path (Join-Path $base 'bad-binary') 'profile'))

    Set-CaseEnvironment 'bad-name' | Out-Null
    $badNameBinary = Write-StandInBinary 'bad-name'
    $badName = Invoke-Installer 'bad-name' @('--name', '../escape', '--binary', $badNameBinary)
    Check 'bad name exit' ($badName.Exit -eq 1) "exit $($badName.Exit)"
    Check 'bad name writes nothing' ((TreeText (Join-Path (Join-Path $base 'bad-name') 'profile')) -eq '') (TreeText (Join-Path (Join-Path $base 'bad-name') 'profile'))

    # The stand-in profile guard refuses real per-user folders even when USERPROFILE is replaced.
    Set-CaseEnvironment 'guard' | Out-Null
    $guardBinary = Write-StandInBinary 'guard'
    $realLocal = [System.Environment]::GetEnvironmentVariable('LOCALAPPDATA', 'User')
    if ([string]::IsNullOrWhiteSpace($realLocal)) {
        $realLocal = $savedEnv['LOCALAPPDATA']
    }
    if (-not [string]::IsNullOrWhiteSpace($realLocal)) {
        $env:LOCALAPPDATA = $realLocal
        $guarded = Invoke-Installer 'guard' @('--binary', $guardBinary)
        Check 'stand-in profile guard' ($guarded.Exit -eq 1 -and $guarded.Stderr.IndexOf('Nothing was changed', [System.StringComparison]::Ordinal) -ge 0) "exit $($guarded.Exit); stderr $($guarded.Stderr)"
    }

    if ($script:Failures -eq 0) {
        Write-OutLine (ConvertTo-Json @{ cases = $script:Cases; failures = 0 } -Compress)
        Remove-Item -LiteralPath $base -Recurse -Force
    } else {
        Write-OutLine (ConvertTo-Json @{ cases = $script:Cases; failures = $script:Failures; kept = $base } -Compress)
    }
    exit $(if ($script:Failures -eq 0) { 0 } else { 1 })
} finally {
    foreach ($name in $savedEnv.Keys) {
        if ($null -eq $savedEnv[$name]) {
            Remove-Item "Env:\$name" -ErrorAction SilentlyContinue
        } else {
            [System.Environment]::SetEnvironmentVariable($name, $savedEnv[$name], 'Process')
        }
    }
}
