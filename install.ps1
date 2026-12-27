# Installs the latest release, or updates the one that's there.
# In a block of its own, so the settings below don't stay in the user's shell.
& {
    $ErrorActionPreference = 'Stop'
    # The progress bar makes the download much slower in Windows PowerShell.
    $ProgressPreference = 'SilentlyContinue'

    $old = Get-Command backend-checker -CommandType Application -ErrorAction SilentlyContinue
    $folder = "$env:LOCALAPPDATA\Programs\backend-checker"
    if ($old) { $folder = Split-Path @($old)[0].Source }

    $temp = Join-Path ([IO.Path]::GetTempPath()) "backend-checker-$PID"
    $null = New-Item -ItemType Directory -Force $temp, $folder
    try {
        $url = 'https://github.com/elajeff/backend-checker/releases/latest/download/backend-checker-windows-x64.zip'
        Invoke-WebRequest $url -OutFile "$temp\new.zip" -UseBasicParsing
        Expand-Archive "$temp\new.zip" $temp
        Copy-Item "$temp\backend-checker.exe" $folder
    } finally {
        Remove-Item -Recurse $temp
    }
    "Installed $(& "$folder\backend-checker.exe" --version) in $folder."

    if (-not $old) {
        # .NET would replace the variables in it, such as %USERPROFILE%, with their values.
        $path = (Get-Item HKCU:\Environment).GetValue('Path', '', 'DoNotExpandEnvironmentNames')
        $path = (@($path -split ';' | Where-Object { $_ }) + $folder) -join ';'
        Set-ItemProperty HKCU:\Environment Path $path -Type ExpandString
        # Tells the other programs that something changed, which the line above doesn't.
        [Environment]::SetEnvironmentVariable('backend-checker', $null, 'User')
        $env:Path += ";$folder"
        'It was added to your PATH. Restart programs that are open, such as your editor.'
    }
}
