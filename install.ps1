# Installs Potato VM, or updates it. Run this in PowerShell:
#   irm https://raw.githubusercontent.com/Meeus9000/potato-vm/main/install.ps1 | iex
#
# It downloads potato.exe from the latest release into your user folder and adds
# that folder to your PATH. It needs no administrator. To use another folder, set
# the variable POTATO_INSTALL_DIR first.

& {
    $ErrorActionPreference = 'Stop'
    # The progress bar makes downloads in Windows PowerShell very slow.
    $ProgressPreference = 'SilentlyContinue'
    $release = 'https://github.com/Meeus9000/potato-vm/releases/latest/download'

    if ($env:OS -ne 'Windows_NT') { throw 'Potato VM needs Windows.' }
    $processor = $env:PROCESSOR_ARCHITEW6432
    if (-not $processor) { $processor = $env:PROCESSOR_ARCHITECTURE }
    if ($processor -ne 'AMD64') { throw 'Potato VM needs a 64-bit Intel or AMD processor.' }

    $folder = $env:POTATO_INSTALL_DIR
    if (-not $folder) { $folder = Join-Path $env:LOCALAPPDATA 'Programs\PotatoVM' }
    $folder = [IO.Path]::GetFullPath($folder).TrimEnd('\')
    $program = Join-Path $folder 'potato.exe'
    $new = Join-Path $folder 'potato.new.exe'
    $old = Join-Path $folder 'potato.old.exe'

    Write-Host 'Downloading Potato VM...'
    [Net.ServicePointManager]::SecurityProtocol =
        [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
    New-Item -ItemType Directory -Force $folder | Out-Null
    try {
        Invoke-WebRequest -UseBasicParsing "$release/potato.exe" -OutFile $new
        Invoke-WebRequest -UseBasicParsing "$release/potato.exe.sha256" -OutFile "$new.sha256"
        $expected = ([IO.File]::ReadAllText("$new.sha256") -split '\s+')[0]
        # Get-FileHash is missing when another PowerShell started this one.
        $sha256 = [Security.Cryptography.SHA256]::Create()
        $actual = [BitConverter]::ToString($sha256.ComputeHash([IO.File]::ReadAllBytes($new)))
        if ($actual.Replace('-', '') -ne $expected) {
            throw 'The download is damaged. Try again.'
        }

        # Windows can rename a program that is running, but not replace it.
        if (Test-Path -LiteralPath $old) {
            Remove-Item -LiteralPath $old -Force -ErrorAction SilentlyContinue
        }
        if (Test-Path -LiteralPath $old) {
            throw 'Close Potato VM, shut down macOS, and try again.'
        }
        if (Test-Path -LiteralPath $program) { Move-Item -LiteralPath $program $old }
        Move-Item -LiteralPath $new $program
        Remove-Item -LiteralPath $old -Force -ErrorAction SilentlyContinue
    } finally {
        Remove-Item -LiteralPath $new, "$new.sha256" -Force -ErrorAction SilentlyContinue
    }

    # Entries such as %USERPROFILE%\bin must stay as they are, so this does not
    # use the simpler SetEnvironmentVariable.
    $key = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey('Environment')
    $path = [string]$key.GetValue('Path', '', 'DoNotExpandEnvironmentNames')
    $known = $path -split ';' |
        ForEach-Object { [Environment]::ExpandEnvironmentVariables($_).TrimEnd('\') }
    if ($known -notcontains $folder) {
        $kind = 'ExpandString'
        if ($key.GetValueNames() -contains 'Path') { $kind = $key.GetValueKind('Path') }
        if ($path -and -not $path.EndsWith(';')) { $path += ';' }
        $key.SetValue('Path', $path + $folder, $kind)
        # This tells other programs that PATH changed.
        [Environment]::SetEnvironmentVariable('POTATO_VM_INSTALLER', $null, 'User')
    }
    $key.Close()
    if (($env:Path -split ';') -notcontains $folder) { $env:Path += ";$folder" }

    Write-Host "Installed $(& $program --version) in $folder"
    $first = (Get-Command potato -CommandType Application -ErrorAction SilentlyContinue |
        Select-Object -First 1).Source
    if ($first -and $first -ne $program) {
        Write-Warning "Windows uses another Potato VM first: $first"
        Write-Warning 'If you installed it with Rust, remove it with: cargo uninstall potato-cli'
    }
    Write-Host 'Type potato to open the menu.'
}
