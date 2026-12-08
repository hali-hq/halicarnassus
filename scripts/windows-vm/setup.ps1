# First-logon setup for the Windows test VM. `create` puts this on the setup ISO
# (hal\setup.ps1) with the files it installs; autounattend.xml runs it once,
# as the auto-logged-on user, elevated. It ends by writing C:\hal\setup-done
# and restarting, so services pick up the new PATH.
$ErrorActionPreference = 'Stop'
$src = Split-Path -Parent $MyInvocation.MyCommand.Path
New-Item -ItemType Directory -Force -Path C:\hal, C:\hal\deploy, C:\hal\logs | Out-Null
Start-Transcript -Path C:\hal\setup.log -Append

function Reg([string]$key, [string]$name, $value, [string]$type = 'DWord') {
    if (-not (Test-Path $key)) { New-Item -Path $key -Force | Out-Null }
    New-ItemProperty -Path $key -Name $name -Value $value -PropertyType $type -Force | Out-Null
}

# virtio drivers (the network card).
pnputil /add-driver "$src\drivers\*.inf" /subdirs /install

# The display stays on: no sleep, no screen saver, no lock screen.
powercfg /change monitor-timeout-ac 0
powercfg /change standby-timeout-ac 0
powercfg /change hibernate-timeout-ac 0
powercfg /hibernate off
Reg 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\Personalization' NoLockScreen 1
Reg 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System' InactivityTimeoutSecs 0
Reg 'HKCU:\Control Panel\Desktop' ScreenSaveActive '0' 'String'

# Windows Update never installs or restarts on its own.
Reg 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\WindowsUpdate\AU' NoAutoUpdate 1
Reg 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\WindowsUpdate\AU' NoAutoRebootWithLoggedOnUsers 1

# Auto-logon for good (the unattend's LogonCount runs out eventually).
$winlogon = 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon'
Reg $winlogon AutoAdminLogon '1' 'String'
Reg $winlogon DefaultUserName $env:USERNAME 'String'
Reg $winlogon DefaultPassword (Get-Content "$src\password" -Raw).Trim() 'String'
Remove-ItemProperty -Path $winlogon -Name AutoLogonCount -ErrorAction SilentlyContinue

# Keep Defender out of the folders builds are copied to and run from.
Add-MpPreference -ExclusionPath C:\hal

# Git for Windows, before sshd starts so its sessions find git on PATH.
Start-Process -Wait -FilePath "$src\Git-arm64.exe" -ArgumentList '/VERYSILENT', '/NORESTART', '/NOCANCEL', '/SP-', '/SUPPRESSMSGBOXES'

# OpenSSH Server, key-only.
Start-Process -Wait -FilePath msiexec.exe -ArgumentList '/i', "$src\OpenSSH-ARM64.msi", '/qn', '/norestart'
$keys = 'C:\ProgramData\ssh\administrators_authorized_keys'
Copy-Item "$src\authorized_keys" $keys -Force
icacls $keys /inheritance:r /grant 'Administrators:F' /grant 'SYSTEM:F' | Out-Null
$config = 'C:\ProgramData\ssh\sshd_config'
if (-not (Test-Path $config)) { Start-Service sshd; Stop-Service sshd }
(Get-Content $config) -replace '^#?PasswordAuthentication .*', 'PasswordAuthentication no' | Set-Content $config
Set-Service sshd -StartupType Automatic
if (-not (Get-NetFirewallRule -Name hal-sshd -ErrorAction SilentlyContinue)) {
    New-NetFirewallRule -Name hal-sshd -DisplayName 'OpenSSH Server (hal)' -Direction Inbound -Protocol TCP -LocalPort 22 -Action Allow -Profile Any | Out-Null
}

'done' | Set-Content C:\hal\setup-done
Stop-Transcript
shutdown /r /t 5 /c "hal setup done"
