$ErrorActionPreference = 'Stop'

# The release's signed Slate.exe, installed for the current user with --install (the same silent install winget uses:
# %LOCALAPPDATA%\Programs\Slate, a Start menu shortcut, and the Installed apps entry "Slate").
$packageArgs = @{
  packageName    = $env:ChocolateyPackageName
  fileType       = 'exe'
  url64bit       = 'https://github.com/jamesccupps/Slate/releases/download/v0.25.0/Slate.exe'
  checksum64     = '37FD7CE342BA9C36BEABFA9E88E7AEFE98BF9E4EF08FA531ABBBB2FBD9A65EFF'
  checksumType64 = 'sha256'
  silentArgs     = '--install'
  validExitCodes = @(0)
  softwareName   = 'Slate'
}

Install-ChocolateyPackage @packageArgs
