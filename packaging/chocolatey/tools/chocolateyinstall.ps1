$ErrorActionPreference = 'Stop'

# The release's signed Slate.exe, installed for the current user with --install (the same silent install winget uses:
# %LOCALAPPDATA%\Programs\Slate, a Start menu shortcut, and the Installed apps entry "Slate").
$packageArgs = @{
  packageName    = $env:ChocolateyPackageName
  fileType       = 'exe'
  url64bit       = 'https://github.com/jamesccupps/Slate/releases/download/v0.24.0/Slate.exe'
  checksum64     = '40786D02C212DB5FFA4F88B08745096D0454FE15CA657918B887CC67E3D3FDD8'
  checksumType64 = 'sha256'
  silentArgs     = '--install'
  validExitCodes = @(0)
  softwareName   = 'Slate'
}

Install-ChocolateyPackage @packageArgs
