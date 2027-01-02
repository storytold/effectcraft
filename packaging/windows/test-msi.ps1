<#
.SYNOPSIS
  Install-test the EffectCraft MSI's folder handling with stub binaries (no Rust build).

.DESCRIPTION
  Builds the MSI around two stand-in executables as 0.0.1 the way releases before this installer
  change are (no App Paths "Path" value), then as 0.0.2 and 0.0.3, validates them (ICE), and, silently and per-machine:
    1. installs 0.0.1 into a folder with spaces and a non-ASCII name (INSTALLFOLDER=...),
    2. upgrades to 0.0.2 without naming a folder: it must stay in that folder (found from the
       installed effectcraft.exe, as there is no Path value yet),
    3. upgrades to 0.0.3 the same way (found from the Path value 0.0.2 wrote),
    4. repairs a damaged (unversioned) CLI there with the wizard's Repair mode,
    5. uninstalls: files, the App Paths registration and the desktop shortcut go,
    6. installs 0.0.3 with no folder and DESKTOPSHORTCUT=0: it must land in Program Files\ArtCraft\EffectCraft (ALLUSERS=1) with no
       desktop shortcut, then uninstalls,
    7. installs 0.0.2 with the default desktop shortcut, deletes it and upgrades to 0.0.3: the
       shortcut must stay away (#5221); upgrades to 0.0.4 with DESKTOPSHORTCUT=1 and to 0.0.5 with
       DESKTOPSHORTCUT=0 must follow the command line, then uninstalls.
  The installs before step 6 take the default desktop shortcut, which upgrades keep while it is there.
  Every install has an all-users Start Menu shortcut; 0.0.1's is advertised, as in releases before effectcraft#5227,
  and from the upgrade to 0.0.2 on it targets the installed effectcraft.exe. Uninstall removes it.
  Before installing, it also evaluates the compiled desktop shortcut condition for both scopes.
  The wizard itself needs a person (or the snapshot steps in the PR); this covers what msiexec /qn
  and upgrades do with the folder. Needs an elevated shell and WiX v5 (`wix`) on PATH.
  Run by .github/workflows/packaging-lint.yml.

.EXAMPLE
  pwsh packaging/windows/test-msi.ps1
#>
param([string] $Work = (Join-Path ([IO.Path]::GetTempPath()) 'effectcraft-msi-test'))
$ErrorActionPreference = 'Stop'
trap { Write-Output "FAILED: $_"; exit 1 }
$Root = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$AppPaths = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\effectcraft.exe'
# A per-machine install's desktop is the Public one.
$DesktopLink = Join-Path ([Environment]::GetFolderPath('CommonDesktopDirectory')) 'EffectCraft.lnk'
# And its Start Menu is the all-users one.
$StartMenuLink = Join-Path ([Environment]::GetFolderPath('CommonPrograms')) 'EffectCraft.lnk'

function Invoke-Native([string] $What, [scriptblock] $Block) {
  Write-Output "==> $What"
  & $Block
  if ($LASTEXITCODE -ne 0) { throw "$What failed with exit code $LASTEXITCODE" }
}
function Invoke-Msiexec([string] $What, [string[]] $Arguments) {
  $log = Join-Path $Work "$($What -replace '\W', '-').log"
  # This existing VM regression deliberately covers the all-users upgrade route.
  $p = Start-Process msiexec.exe -ArgumentList ($Arguments + 'ALLUSERS=1', '/qn', '/norestart', '/l*v', "`"$log`"") -PassThru
  if (-not $p.WaitForExit(300000)) { $p.Kill(); throw "msiexec ($What) exceeded five minutes; see $log" }
  if ($p.ExitCode -ne 0) { Get-Content $log -Tail 60; throw "msiexec ($What) exited $($p.ExitCode)" }
  Write-Output "ok $What"
}
function Assert-InstalledIn([string] $Dir, [switch] $NoPathValue) {
  foreach ($exe in 'effectcraft.exe', 'effectcraft-cli.exe') {
    if (-not (Test-Path -LiteralPath (Join-Path $Dir $exe))) { throw "$exe is not in $Dir" }
  }
  $key = Get-ItemProperty -LiteralPath $AppPaths
  $want = Join-Path $Dir 'effectcraft.exe'
  if ($key.'(default)' -ne $want) { throw "App Paths points at '$($key.'(default)')', expected '$want'" }
  if ($NoPathValue) {
    if ($null -ne $key.Path) { throw "the legacy package wrote an App Paths Path value" }
  } elseif ($key.Path.TrimEnd('\') -ne $Dir.TrimEnd('\')) {
    throw "App Paths Path is '$($key.Path)', expected '$Dir'"
  }
  Write-Output "ok installed in $Dir"
}
function Assert-DesktopShortcut([bool] $Present) {
  if ((Test-Path -LiteralPath $DesktopLink) -ne $Present) { throw "desktop shortcut present: $(-not $Present), expected $Present" }
  Write-Output "ok desktop shortcut present: $Present"
}
# Present: the shortcut must open the installed effectcraft.exe (an advertised one reads as the icon
# file, effectcraft#5227). Absent: pass no folder. -Advertised: the legacy package's shortcut, which
# names the product rather than a file, so only its presence is checked.
function Assert-StartMenuShortcut([string] $Dir, [switch] $Advertised) {
  if (-not $Dir) {
    if (Test-Path -LiteralPath $StartMenuLink) { throw "uninstall left the Start Menu shortcut $StartMenuLink behind" }
    Write-Output 'ok no Start Menu shortcut'
    return
  }
  if (-not (Test-Path -LiteralPath $StartMenuLink)) { throw "no Start Menu shortcut at $StartMenuLink" }
  if ($Advertised) {
    Write-Output 'ok advertised Start Menu shortcut present'
    return
  }
  $target = (New-Object -ComObject WScript.Shell).CreateShortcut($StartMenuLink).TargetPath
  $want = Join-Path $Dir 'effectcraft.exe'
  if ($target -ne $want) { throw "the Start Menu shortcut targets '$target', expected '$want'" }
  Write-Output "ok Start Menu shortcut targets $want"
}

Remove-Item -Recurse -Force $Work -ErrorAction SilentlyContinue
$Bin = Join-Path $Work 'bin'
New-Item -ItemType Directory -Force -Path $Bin | Out-Null
# The MSI only copies these. The app is versioned (it embeds VERSIONINFO); the real CLI has no
# version resource, so its stand-in is an unversioned file too: Windows Installer keeps a changed
# unversioned file on repair unless the repair mode forces it.
Copy-Item (Join-Path $env:SystemRoot 'System32\cmd.exe') (Join-Path $Bin 'effectcraft.exe')
[IO.File]::WriteAllText((Join-Path $Bin 'effectcraft-cli.exe'), 'effectcraft-cli stand-in')
[IO.File]::WriteAllText((Join-Path $Bin 'NOTICE'), 'Test fixture notice')

# 0.0.1 stands in for releases before this installer change: the same package without the App
# Paths "Path" value or modern InstallDir/InstallFolder records.
$Wxs = Join-Path $PSScriptRoot 'effectcraft.wxs'
$LegacyWxs = Join-Path $Work 'effectcraft-legacy.wxs'
$pathValue = '(?m)^.*<RegistryValue [^>]*Name="(?:Path|InstallDir|InstallFolder)"[^>]*/>\r?\n'
$text = Get-Content -Raw $Wxs
if ($text -notmatch $pathValue) { throw "no App Paths Path value in $Wxs to leave out" }
$text = $text -replace $pathValue, ''
# Those releases also had the advertised Start Menu shortcut inside effectcraft.exe's File, not the
# plain one in its own component (effectcraft#5227), so the upgrade covers advertised to plain.
$plainShortcut = '(?ms)^[ \t]*<Component Id="StartMenuShortcut"[^>]*>.*?</Component>\r?\n'
if ($text -notmatch $plainShortcut) { throw "no StartMenuShortcut component in $Wxs to leave out" }
$text = $text -replace $plainShortcut, ''
$exeFile = '(?m)^([ \t]*)<File Id="EffectcraftExe"([^>]*?)\s*/>'
if ($text -notmatch $exeFile) { throw "no self-closing EffectcraftExe File in $Wxs to put the advertised shortcut in" }
$text = $text -replace $exeFile, ('$1<File Id="EffectcraftExe"$2>' + "`n" +
  '$1  <Shortcut Id="StartMenuShortcut" Directory="ProgramMenuFolder" Name="EffectCraft" Description="EffectCraft motion graphics and visual effects" WorkingDirectory="INSTALLFOLDER" Advertise="yes" Icon="EffectcraftIcon.ico" IconIndex="0" />' + "`n" +
  '$1</File>')
[IO.File]::WriteAllText($LegacyWxs, $text)
# The legacy source lives in the scratch folder, so its local include must travel with it.
Copy-Item (Join-Path $PSScriptRoot 'install-policy.wxi') (Join-Path $Work 'install-policy.wxi')

$Msi = @{}
foreach ($v in '0.0.1', '0.0.2', '0.0.3', '0.0.4', '0.0.5') {
  $Msi[$v] = Join-Path $Work "effectcraft-$v.msi"
  $src = if ($v -eq '0.0.1') { $LegacyWxs } else { $Wxs }
  Invoke-Native "wix build $v" {
    wix build $src (Join-Path $PSScriptRoot 'installer-ui.wxs') -arch x64 `
      -d "Version=$v" -d "BinDir=$Bin" -d "IconPath=$(Join-Path $Root 'assets\app-icon\effectcraft.ico')" -o $Msi[$v]
  }
  Invoke-Native "wix msi validate $v" { wix msi validate $Msi[$v] }
}

# The desktop shortcut default (#5221), in Windows Installer's own evaluator and without installing:
# on for a first install; on for an upgrade only while the old shortcut is still on the desktop of
# the chosen scope; and never over a value given on the command line. The install steps below run
# per-machine only, so this is what covers an upgrade for one account.
function Read-MsiColumn($Database, [string] $Sql) {
  $view = $Database.OpenView($Sql)
  try {
    [void] $view.Execute()
    while ($null -ne ($record = $view.Fetch())) {
      $record.GetType().InvokeMember('StringData', 'GetProperty', $null, $record, @(1))
      [void] [Runtime.InteropServices.Marshal]::FinalReleaseComObject($record)
    }
  } finally {
    [void] $view.Close()
    [void] [Runtime.InteropServices.Marshal]::FinalReleaseComObject($view)
  }
}
$Installer = New-Object -ComObject WindowsInstaller.Installer
$Database = $Installer.OpenDatabase($Msi['0.0.3'], 0)
$Session = $null
try {
  if (@(Read-MsiColumn $Database 'SELECT `Value` FROM `Property` WHERE `Property` = ''DESKTOPSHORTCUT''').Count) {
    throw 'DESKTOPSHORTCUT has a static default, so an upgrade cannot leave a deleted shortcut away'
  }
  $setDesktop = @(Read-MsiColumn $Database 'SELECT `Action` FROM `CustomAction` WHERE `Source` = ''DESKTOPSHORTCUT''')
  if ($setDesktop.Count -ne 1) { throw "expected one action that sets DESKTOPSHORTCUT, found $($setDesktop.Count)" }
  $type = [int] @(Read-MsiColumn $Database ('SELECT `Type` FROM `CustomAction` WHERE `Action` = ''' + $setDesktop[0] + ''''))[0]
  # msidbCustomActionTypeFirstSequence: if it ran again in the execute sequence, it would tick the
  # box back on after the wizard unticked it.
  if (($type -band 256) -eq 0) { throw "$($setDesktop[0]) must run only in the first sequence" }
  foreach ($sequence in 'InstallUISequence', 'InstallExecuteSequence') {
    $at = [int] @(Read-MsiColumn $Database ('SELECT `Sequence` FROM `' + $sequence + '` WHERE `Action` = ''' + $setDesktop[0] + ''''))[0]
    foreach ($before in 'AppSearch', 'FindRelatedProducts', 'LaunchConditions') {
      $beforeAt = [int] @(Read-MsiColumn $Database ('SELECT `Sequence` FROM `' + $sequence + '` WHERE `Action` = ''' + $before + ''''))[0]
      if ($at -le $beforeAt) { throw "$sequence sets the desktop shortcut default before $before" }
    }
  }
  $condition = @(Read-MsiColumn $Database ('SELECT `Condition` FROM `InstallExecuteSequence` WHERE `Action` = ''' + $setDesktop[0] + ''''))[0]
  # The searches for the all-users and the user's own desktop must read the folders Windows
  # resolves (the common desktop is where a per-machine shortcut is installed and can be moved away
  # from %PUBLIC%\Desktop), not a path built by hand, and not [DesktopFolder], which AppSearch
  # resolves for the first context, before the wizard's scope page. Follow the compiled tables from
  # the property's AppSearch signature through the DrLocator parents.
  function Assert-ResolvedDesktopSearch([string] $Property, [int] $Root, [string] $Name) {
    $signature = @(Read-MsiColumn $Database ('SELECT `Signature_` FROM `AppSearch` WHERE `Property` = ''' + $Property + ''''))
    if ($signature.Count -ne 1) { throw "expected one search for $Property, found $($signature.Count)" }
    $reached = @($signature[0])
    for ($i = 0; $i -lt $reached.Count; $i++) {
      foreach ($parent in @(Read-MsiColumn $Database ('SELECT `Parent` FROM `DrLocator` WHERE `Signature_` = ''' + $reached[$i] + ''''))) {
        if ($parent -and $reached -notcontains $parent) { $reached += $parent }
      }
      foreach ($path in @(Read-MsiColumn $Database ('SELECT `Path` FROM `DrLocator` WHERE `Signature_` = ''' + $reached[$i] + ''''))) {
        if ($path) { throw "the $Property search builds its folder by hand: $path" }
      }
    }
    $found = $false
    foreach ($signature in $reached) {
      $keys = @(Read-MsiColumn $Database ('SELECT `Key` FROM `RegLocator` WHERE `Signature_` = ''' + $signature + ''' AND `Name` = ''' + $Name + ''' AND `Root` = ' + $Root))
      if ($keys -contains 'SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\Shell Folders') { $found = $true }
    }
    if (-not $found) { throw "the $Property search does not read the $Name value of the Shell Folders key" }
    Write-Output "ok $Property reads the resolved $Name folder"
  }
  Assert-ResolvedDesktopSearch 'EXISTINGDESKTOPSHORTCUT_MACHINE' 2 'Common Desktop'
  Assert-ResolvedDesktopSearch 'EXISTINGDESKTOPSHORTCUT_PERUSER' 1 'Desktop'
  $Session = $Installer.OpenPackage($Msi['0.0.3'], 1)
  $upgrade = '{00000000-0000-0000-0000-000000000000}'
  $userLink = 'C:\Users\Someone\Desktop\EffectCraft.lnk'
  $commonLink = 'D:\Moved\Common Desktop\EffectCraft.lnk'
  # Name, ALLUSERS, DESKTOPSHORTCUT, WIX_UPGRADE_DETECTED, UILevel (5 = the wizard runs), shortcut found
  # in [DesktopFolder], on the user's own desktop, on the all-users desktop, sets it. With no wizard
  # ALLUSERS is final at AppSearch, so [DesktopFolder] is the folder of the chosen scope and that search
  # holds for both. With the wizard, [DesktopFolder] may be the common desktop although the user picks
  # "Only for me" (ALLUSERS=1 on the command line), so only the own-desktop search counts for that scope.
  foreach ($case in @(
      @('first install for me', '', '', '', 5, '', '', '', 1),
      @('first install for everyone', '1', '', '', 5, '', '', '', 1),
      @('first install, DESKTOPSHORTCUT=0', '1', '0', '', 5, '', '', '', 0),
      @('update for me, shortcut still there', '', '', $upgrade, 5, $userLink, $userLink, '', 1),
      @('update for me, shortcut deleted', '', '', $upgrade, 5, '', '', '', 0),
      @('update for me, a shortcut only on the all-users desktop', '', '', $upgrade, 5, '', '', $commonLink, 0),
      @('update for everyone, shortcut still there', '1', '', $upgrade, 5, $commonLink, '', $commonLink, 1),
      @('update for everyone, shortcut deleted', '1', '', $upgrade, 5, '', '', '', 0),
      @('update for everyone, a shortcut only on the user desktop', '1', '', $upgrade, 5, $userLink, $userLink, '', 0),
      @('update, shortcut still there, DESKTOPSHORTCUT=0', '1', '0', $upgrade, 5, '', '', $commonLink, 0),
      @('update with ALLUSERS=1 given, "Only for me", shortcut still on the user desktop', '', '', $upgrade, 5, '', $userLink, '', 1),
      @('update with ALLUSERS=1 given, "Only for me", shortcut only on the common desktop', '', '', $upgrade, 5, $commonLink, '', $commonLink, 0),
      @('silent update for me, shortcut still there', '', '', $upgrade, 2, $userLink, $userLink, '', 1),
      @('silent update for me, shortcut deleted', '', '', $upgrade, 2, '', '', $commonLink, 0),
      @('silent update for everyone, shortcut still there (found as [DesktopFolder])', '1', '', $upgrade, 2, $commonLink, '', '', 1),
      @('silent update for everyone, shortcut deleted', '1', '', $upgrade, 2, '', '', '', 0),
      @('silent update, shortcut still there, DESKTOPSHORTCUT=0', '1', '0', $upgrade, 2, $commonLink, '', '', 0))) {
    foreach ($property in @(@('ALLUSERS', 1), @('DESKTOPSHORTCUT', 2), @('WIX_UPGRADE_DETECTED', 3), @('UILevel', 4), @('EXISTINGDESKTOPSHORTCUT_USER', 5), @('EXISTINGDESKTOPSHORTCUT_PERUSER', 6), @('EXISTINGDESKTOPSHORTCUT_MACHINE', 7))) {
      $value = if ($property[0] -eq 'UILevel') { [string] $case[$property[1]] } else { $case[$property[1]] }
      [void] $Session.GetType().InvokeMember('Property', 'SetProperty', $null, $Session, @($property[0], $value))
    }
    if ($Session.EvaluateCondition($condition) -ne $case[8]) { throw "desktop shortcut default, $($case[0]): expected $($case[8])" }
  }
  Write-Output 'ok desktop shortcut default: first install, upgrade with and without the shortcut for both scopes, with and without the wizard, command line'
} finally {
  if ($Session) { [void] [Runtime.InteropServices.Marshal]::FinalReleaseComObject($Session) }
  [void] [Runtime.InteropServices.Marshal]::FinalReleaseComObject($Database)
  [void] [Runtime.InteropServices.Marshal]::FinalReleaseComObject($Installer)
}

# Spaces and a non-ASCII letter (written as a char so the script's own encoding doesn't matter).
$Custom = Join-Path $env:SystemDrive "EffectCraft Test $([char]0x00DC)nicode\My Apps"
$Default = Join-Path $env:ProgramFiles 'ArtCraft\EffectCraft'
if (Test-Path -LiteralPath $AppPaths) { throw 'EffectCraft is already installed here; run this on a clean machine' }

Invoke-Msiexec 'install the legacy package to a custom folder' @('/i', "`"$($Msi['0.0.1'])`"", "INSTALLFOLDER=`"$Custom`"")
Assert-InstalledIn $Custom -NoPathValue
Assert-DesktopShortcut $true
Assert-StartMenuShortcut $Custom -Advertised
if (Test-Path -LiteralPath $Default) { throw "a custom install also wrote $Default" }

Invoke-Msiexec 'upgrade the legacy install without a folder' @('/i', "`"$($Msi['0.0.2'])`"")
Assert-InstalledIn $Custom
Assert-StartMenuShortcut $Custom
if (Test-Path -LiteralPath $Default) { throw "the upgrade moved the install to $Default" }

Invoke-Msiexec 'upgrade again without a folder' @('/i', "`"$($Msi['0.0.3'])`"")
Assert-InstalledIn $Custom
Assert-DesktopShortcut $true
Assert-StartMenuShortcut $Custom
# Read single values: Get-ItemProperty throws on some machines' malformed Uninstall entries.
$arp = @(Get-ChildItem 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall' |
  ForEach-Object { if ($_.GetValue('DisplayName') -eq 'EffectCraft') { $_.GetValue('DisplayVersion') } })
if ($arp.Count -ne 1 -or $arp[0] -ne '0.0.3') { throw "expected one EffectCraft 0.0.3 in Apps, found: $($arp -join ', ')" }

# Repair the way the wizard's Repair button does: damage the CLI in place (a later write time, as a
# user edit or corruption would have), repair with the wizard's REINSTALLMODE, compare contents.
$mode = [regex]::Match((Get-Content -Raw (Join-Path $PSScriptRoot 'installer-ui.wxs')), 'Event="ReinstallMode" Value="([^"]+)"').Groups[1].Value
if (-not $mode) { throw 'no ReinstallMode in installer-ui.wxs' }
$cli = Join-Path $Custom 'effectcraft-cli.exe'
Start-Sleep -Seconds 2
[IO.File]::WriteAllText($cli, 'damaged')
Invoke-Msiexec "repair ($mode)" @('/i', "`"$($Msi['0.0.3'])`"", 'REINSTALL=ALL', "REINSTALLMODE=$mode")
Assert-InstalledIn $Custom
if ((Get-FileHash -LiteralPath $cli).Hash -ne (Get-FileHash -LiteralPath (Join-Path $Bin 'effectcraft-cli.exe')).Hash) {
  throw "repair ($mode) left the damaged effectcraft-cli.exe in place"
}
Write-Output "ok repair ($mode) restored effectcraft-cli.exe"

Invoke-Msiexec 'uninstall the custom install' @('/x', "`"$($Msi['0.0.3'])`"")
if (Test-Path -LiteralPath (Join-Path $Custom 'effectcraft.exe')) { throw 'uninstall left effectcraft.exe behind' }
if (Test-Path -LiteralPath $AppPaths) { throw 'uninstall left the App Paths registration behind' }
Assert-DesktopShortcut $false
Assert-StartMenuShortcut ''

Invoke-Msiexec 'install to the default folder without a desktop shortcut' @('/i', "`"$($Msi['0.0.3'])`"", 'DESKTOPSHORTCUT=0')
Assert-InstalledIn $Default
Assert-DesktopShortcut $false
Assert-StartMenuShortcut $Default
Invoke-Msiexec 'uninstall the default install' @('/x', "`"$($Msi['0.0.3'])`"")
if (Test-Path -LiteralPath (Join-Path $Default 'effectcraft.exe')) { throw 'uninstall left effectcraft.exe behind' }

# A deleted desktop shortcut stays away on upgrade (#5221): the ArtCraft Launcher updates with no
# properties, so deleting it is the only way its users can say no. The command line still wins.
Invoke-Msiexec 'install with the default desktop shortcut' @('/i', "`"$($Msi['0.0.2'])`"")
Assert-InstalledIn $Default
Assert-DesktopShortcut $true
Remove-Item -LiteralPath $DesktopLink
Invoke-Msiexec 'upgrade after the desktop shortcut was deleted' @('/i', "`"$($Msi['0.0.3'])`"")
Assert-InstalledIn $Default
Assert-DesktopShortcut $false
Invoke-Msiexec 'upgrade with DESKTOPSHORTCUT=1' @('/i', "`"$($Msi['0.0.4'])`"", 'DESKTOPSHORTCUT=1')
Assert-DesktopShortcut $true
Invoke-Msiexec 'upgrade with DESKTOPSHORTCUT=0' @('/i', "`"$($Msi['0.0.5'])`"", 'DESKTOPSHORTCUT=0')
Assert-DesktopShortcut $false
Invoke-Msiexec 'uninstall the upgraded default install' @('/x', "`"$($Msi['0.0.5'])`"")
if (Test-Path -LiteralPath (Join-Path $Default 'effectcraft.exe')) { throw 'uninstall left effectcraft.exe behind' }
Assert-StartMenuShortcut ''
Write-Output 'MSI folder and desktop shortcut handling ok'
