$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$directory = $env:CMDN_LAUNCHER_DIRECTORY
if (-not $directory) { throw 'Missing cmdn launcher directory.' }

$key = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey('Environment')
try {
    $raw = [string]$key.GetValue('Path', '', 'DoNotExpandEnvironmentNames')
    $entries = $raw.Split(';')
    $remaining = @($entries | Where-Object { $_.Trim().Trim('"').TrimEnd('\') -ine $directory })
    if ($env:CMDN_REMOVE_LAUNCHER -eq '1') {
        $updated = [string]::Join(';', $remaining)
    } elseif ($remaining.Count -ne $entries.Count) {
        exit 0
    } else {
        $updated = if ($raw) { "$raw;$directory" } else { $directory }
    }
    if ($updated -ceq $raw) { exit 0 }
    $kind = if ($key.GetValueNames() -contains 'Path') { $key.GetValueKind('Path') } else { 'ExpandString' }
    $key.SetValue('Path', $updated, $kind)
} finally {
    $key.Dispose()
}

Add-Type -Namespace Cmdn -Name EnvironmentNotification -MemberDefinition @'
[System.Runtime.InteropServices.DllImport("user32.dll", CharSet = System.Runtime.InteropServices.CharSet.Unicode)]
public static extern System.IntPtr SendMessageTimeout(
    System.IntPtr window, uint message, System.UIntPtr param, string section,
    uint flags, uint timeout, out System.UIntPtr result);
'@
$result = [UIntPtr]::Zero
[void][Cmdn.EnvironmentNotification]::SendMessageTimeout([IntPtr]0xffff, 0x1a, [UIntPtr]::Zero, 'Environment', 2, 1000, [ref]$result)
