# Packs totem-tray.exe into the installer totem-tray.msi, only with what is a part of Windows.
# It installs for the current user, so Windows doesn't ask for an administrator.
$ErrorActionPreference = 'Stop'

# These two must never change, otherwise a new version can't replace the installed one.
$upgradeCode = '{DC8DF89A-D0A7-4C03-8A09-060D63D12AB3}'
$componentId = '{FFBEEDE2-0EF2-46A6-8F96-22390C469710}'

$root = Split-Path $PSScriptRoot
$work = "$root\target\tray"
$program = Get-Item "$work\totem-tray.exe"
$icon = Get-Item "$PSScriptRoot\totem-tray.ico"
$msi = "$root\totem-tray.msi"
$version = [version]$program.VersionInfo.FileVersion

# The names inside of the installer can't contain a hyphen.
Copy-Item $program "$work\TotemTray.exe"
makecab.exe "$work\TotemTray.exe" "$work\TotemTray.cab" | Out-Null
if ($LASTEXITCODE) { throw 'makecab failed' }
$cabinet = Get-Item "$work\TotemTray.cab"

# The objects of Windows Installer don't describe their methods, so PowerShell can't call them directly.
function Invoke-Method($object, [string]$name, [object[]]$arguments) {
    [__ComObject].InvokeMember($name, 'InvokeMethod', $null, $object, $arguments)
}
function Set-Value($object, [string]$name, $index, $value) {
    [__ComObject].InvokeMember($name, 'SetProperty', $null, $object, @($index, $value)) | Out-Null
}

$installer = New-Object -ComObject WindowsInstaller.Installer
$createNew = 3
$database = Invoke-Method $installer 'OpenDatabase' $msi, $createNew

function Invoke-Sql([string]$sql, $record) {
    $view = Invoke-Method $database 'OpenView' $sql
    Invoke-Method $view 'Execute' $record | Out-Null
    Invoke-Method $view 'Close' | Out-Null
}

# Columns end with the number of those that form the primary key.
function Add-Table([string]$name, [string[]]$columns, [int]$keys, [object[]]$rows) {
    $names = $columns | ForEach-Object { '`{0}`' -f $_.Split(' ')[0] }
    $definitions = for ($i = 0; $i -lt $columns.Count; $i++) { $names[$i] + ' ' + $columns[$i].Split(' ', 2)[1] }
    Invoke-Sql ('CREATE TABLE `{0}` ({1} PRIMARY KEY {2})' -f $name, ($definitions -join ', '), ($names[0..($keys - 1)] -join ', '))
    foreach ($row in $rows) {
        $record = Invoke-Method $installer 'CreateRecord' $columns.Count
        for ($i = 0; $i -lt $row.Count; $i++) {
            if ($row[$i] -is [IO.FileInfo]) { Invoke-Method $record 'SetStream' ($i + 1), $row[$i].FullName | Out-Null }
            elseif ($row[$i] -is [int]) { Set-Value $record 'IntegerData' ($i + 1) $row[$i] }
            elseif ($null -ne $row[$i]) { Set-Value $record 'StringData' ($i + 1) $row[$i] }
        }
        $markers = (, '?' * $columns.Count) -join ', '
        Invoke-Sql ('INSERT INTO `{0}` ({1}) VALUES ({2})' -f $name, ($names -join ', '), $markers) $record
    }
}

$id = 'CHAR(72) NOT NULL'
$text = 'CHAR(255)'

Add-Table 'Property' "Property $id", 'Value LONGCHAR NOT NULL LOCALIZABLE' 1 @(
    ('ProductName', 'Totem Battery'),
    ('ProductVersion', $version.ToString(3)),
    ('ProductCode', [guid]::NewGuid().ToString('B').ToUpper()),
    ('UpgradeCode', $upgradeCode),
    ('ProductLanguage', '1033'),
    ('Manufacturer', 'KiskaLE'),
    ('ARPURLINFOABOUT', 'https://github.com/KiskaLE/totem-rmk'),
    ('ARPPRODUCTICON', 'TotemTray.ico'),
    ('ARPNOMODIFY', '1'),
    ('SecureCustomProperties', 'OLDVERSION'),
    # Replace the program even if the installed one has the same or a higher version.
    ('REINSTALLMODE', 'amus')
)
Add-Table 'Upgrade' 'UpgradeCode CHAR(38) NOT NULL', 'VersionMin CHAR(20)', 'VersionMax CHAR(20)', "Language $text", 'Attributes LONG NOT NULL', "Remove $text", "ActionProperty $id" 5 @(
    , ($upgradeCode, '0.0.0', $null, $null, 256, $null, 'OLDVERSION')
)

Add-Table 'Directory' "Directory $id", 'Directory_Parent CHAR(72)', 'DefaultDir CHAR(255) NOT NULL LOCALIZABLE' 1 @(
    ('TARGETDIR', $null, 'SourceDir'),
    ('LocalAppDataFolder', 'TARGETDIR', '.'),
    ('ProgramsFolder', 'LocalAppDataFolder', 'Programs'),
    ('INSTALLDIR', 'ProgramsFolder', 'TOTEMBAT|Totem Battery'),
    ('ProgramMenuFolder', 'TARGETDIR', '.')
)
Add-Table 'Feature' 'Feature CHAR(38) NOT NULL', 'Feature_Parent CHAR(38)', 'Title CHAR(64) LOCALIZABLE', "Description $text LOCALIZABLE", 'Display SHORT', 'Level SHORT NOT NULL', 'Directory_ CHAR(72)', 'Attributes SHORT NOT NULL' 1 @(
    , ('TotemTray', $null, 'Totem Battery', $null, 1, 1, 'INSTALLDIR', 0)
)
Add-Table 'Component' "Component $id", 'ComponentId CHAR(38)', "Directory_ $id", 'Attributes SHORT NOT NULL', "Condition $text", 'KeyPath CHAR(72)' 1 @(
    # In the folder of a user, Windows Installer wants a registry value as the proof of the installation.
    , ('TotemTray', $componentId, 'INSTALLDIR', 4, $null, 'Installed')
)
Add-Table 'FeatureComponents' 'Feature_ CHAR(38) NOT NULL', "Component_ $id" 2 @(
    , ('TotemTray', 'TotemTray')
)
Add-Table 'Registry' "Registry $id", 'Root SHORT NOT NULL', 'Key CHAR(255) NOT NULL LOCALIZABLE', "Name $text LOCALIZABLE", 'Value LONGCHAR LOCALIZABLE', "Component_ $id" 1 @(
    , ('Installed', 1, 'Software\TotemTray', 'Folder', '[INSTALLDIR]', 'TotemTray')
)
Add-Table 'File' "File $id", "Component_ $id", 'FileName CHAR(255) NOT NULL LOCALIZABLE', 'FileSize LONG NOT NULL', 'Version CHAR(72)', 'Language CHAR(20)', 'Attributes SHORT', 'Sequence SHORT NOT NULL' 1 @(
    , ('TotemTray.exe', 'TotemTray', 'TOTEMTRA.EXE|totem-tray.exe', [int]$program.Length, $version.ToString(), '0', 512, 1)
)
Add-Table 'Media' 'DiskId SHORT NOT NULL', 'LastSequence SHORT NOT NULL', 'DiskPrompt CHAR(64) LOCALIZABLE', "Cabinet $text", 'VolumeLabel CHAR(32)', 'Source CHAR(72)' 1 @(
    , (1, 1, $null, '#TotemTray.cab', $null, $null)
)
Add-Table 'Shortcut' "Shortcut $id", "Directory_ $id", 'Name CHAR(128) NOT NULL LOCALIZABLE', "Component_ $id", "Target $id", "Arguments $text", "Description $text LOCALIZABLE", 'Hotkey SHORT', 'Icon_ CHAR(72)', 'IconIndex SHORT', 'ShowCmd SHORT', 'WkDir CHAR(72)' 1 @(
    , ('StartMenu', 'ProgramMenuFolder', 'TOTEMBAT|Totem Battery', 'TotemTray', '[#TotemTray.exe]', $null, 'Shows the battery of the Totem keyboard')
)
# Folders that are empty after the program has been removed.
Add-Table 'RemoveFile' "FileKey $id", "Component_ $id", "FileName $text LOCALIZABLE", "DirProperty $id", 'InstallMode SHORT NOT NULL' 1 @(
    ('InstallFolder', 'TotemTray', $null, 'INSTALLDIR', 2),
    ('ProgramsFolder', 'TotemTray', $null, 'ProgramsFolder', 2)
)

Add-Table 'Icon' "Name $id", 'Data OBJECT NOT NULL' 1 @(, ('TotemTray.ico', $icon))
Add-Table 'Binary' "Name $id", 'Data OBJECT NOT NULL' 1 @(, ('TotemTray', $program))
# None of them refers to the installed file. If Windows Installer believed that the file isn't there,
# it would fail with the error 2753 and even uninstalling wouldn't work.
$fromBinary = 2; $fromFolder = 34; $setProperty = 51; $ignoreResult = 64; $dontWait = 128
Add-Table 'CustomAction' "Action $id", 'Type SHORT NOT NULL', 'Source CHAR(72)', "Target $text" 1 @(
    ('Repair', $setProperty, 'REINSTALL', 'ALL'),
    ('QuitRunning', ($fromBinary + $ignoreResult), 'TotemTray', '/quit'),
    ('CleanUp', ($fromBinary + $ignoreResult), 'TotemTray', '/uninstall "[INSTALLDIR]totem-tray.exe"'),
    ('Start', ($fromFolder + $ignoreResult + $dontWait), 'INSTALLDIR', '"[INSTALLDIR]totem-tray.exe"')
)
# Without this, opening the same installer again wouldn't bring missing files back.
$repair = 'Repair', 'Installed AND NOT REINSTALL AND NOT REMOVE', 10

$sequence = "Action $id", "Condition $text", 'Sequence SHORT'
Add-Table 'InstallUISequence' $sequence 1 @(
    $repair,
    ('FindRelatedProducts', $null, 25),
    ('CostInitialize', $null, 800),
    ('FileCost', $null, 900),
    ('CostFinalize', $null, 1000),
    ('ExecuteAction', $null, 1300)
)
Add-Table 'InstallExecuteSequence' $sequence 1 @(
    $repair,
    ('FindRelatedProducts', $null, 25),
    ('CostInitialize', $null, 800),
    ('FileCost', $null, 900),
    ('CostFinalize', $null, 1000),
    ('QuitRunning', 'REMOVE<>"ALL"', 1310),
    ('CleanUp', 'REMOVE="ALL" AND NOT UPGRADINGPRODUCTCODE', 1320),
    ('InstallValidate', $null, 1400),
    ('InstallInitialize', $null, 1500),
    ('RemoveExistingProducts', $null, 1510),
    ('ProcessComponents', $null, 1600),
    ('UnpublishFeatures', $null, 1800),
    ('RemoveRegistryValues', $null, 2600),
    ('RemoveShortcuts', $null, 3200),
    ('RemoveFiles', $null, 3500),
    ('InstallFiles', $null, 4000),
    ('CreateShortcuts', $null, 4500),
    ('WriteRegistryValues', $null, 5000),
    ('RegisterUser', $null, 6000),
    ('RegisterProduct', $null, 6100),
    ('PublishFeatures', $null, 6300),
    ('PublishProduct', $null, 6400),
    ('InstallFinalize', $null, 6600),
    ('Start', 'REMOVE<>"ALL"', 6700)
)
Add-Table 'AdminUISequence' $sequence 1 @(
    ('CostInitialize', $null, 800),
    ('FileCost', $null, 900),
    ('CostFinalize', $null, 1000),
    ('ExecuteAction', $null, 1300)
)
Add-Table 'AdminExecuteSequence' $sequence 1 @(
    ('CostInitialize', $null, 800),
    ('FileCost', $null, 900),
    ('CostFinalize', $null, 1000),
    ('InstallValidate', $null, 1400),
    ('InstallInitialize', $null, 1500),
    ('InstallAdminPackage', $null, 3900),
    ('InstallFiles', $null, 4000),
    ('InstallFinalize', $null, 6600)
)

$stream = Invoke-Method $installer 'CreateRecord' 1
Invoke-Method $stream 'SetStream' 1, $cabinet.FullName | Out-Null
Invoke-Sql 'INSERT INTO `_Streams` (`Name`, `Data`) VALUES (''TotemTray.cab'', ?)' $stream

$summary = [__ComObject].InvokeMember('SummaryInformation', 'GetProperty', $null, $database, @(20))
$compressed = 2; $withoutAdministrator = 8
@{
    2 = 'Installation Database'
    3 = 'Totem Battery'
    4 = 'KiskaLE'
    7 = 'Intel;1033'                             # any processor, English
    9 = [guid]::NewGuid().ToString('B').ToUpper() # every installer needs its own
    14 = 500                                     # Windows Installer 5
    15 = $compressed + $withoutAdministrator
    19 = 2                                       # opening read-only is recommended
}.GetEnumerator() | ForEach-Object { Set-Value $summary 'Property' $_.Key $_.Value }
Invoke-Method $summary 'Persist' | Out-Null
Invoke-Method $database 'Commit' | Out-Null
"$msi, version $($version.ToString(3))"
