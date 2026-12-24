# Run only under a disposable Windows account, with a gate-open host executable.
param(
    [Parameter(Mandatory = $true)][string]$Executable,
    [Parameter(Mandatory = $true)][switch]$DisposableAccount
)
$ErrorActionPreference = 'Stop'
if (!$DisposableAccount) { throw 'This test requires a disposable Windows account.' }
$key = 'Software\Google\Chrome\NativeMessagingHosts\com.cortexkit.cerebellum'
$regPath = "Registry::HKEY_CURRENT_USER\$key"
if (Test-Path -LiteralPath $regPath) { throw "Refusing to replace an existing Chrome registration: $regPath" }
$scratch = Join-Path ([System.IO.Path]::GetTempPath()) "cknh-register-$([guid]::NewGuid())"
$oldAppData = $env:LOCALAPPDATA
$env:LOCALAPPDATA = $scratch

function Invoke-Unregister {
    $output = & $exe.FullName --unregister 2>&1
    if ($LASTEXITCODE -ne 0 -or $output) { throw "--unregister exited $LASTEXITCODE`: $output" }
}

try {
    # Build servers can alias the Cargo directory with a mapped drive. Run a
    # copy from the disposable directory so both path readings use one drive.
    New-Item -ItemType Directory -Path $scratch | Out-Null
    $hostCopy = Join-Path $scratch 'ck-cerebellum-native-host.exe'
    Copy-Item -LiteralPath $Executable -Destination $hostCopy
    $exe = Get-Item -LiteralPath $hostCopy
    $manifestPath = Join-Path $scratch 'CortexKit\cerebellum\com.cortexkit.cerebellum.json'
    $first = $null
    foreach ($attempt in 1, 2) {
        & $exe.FullName --register
        if ($LASTEXITCODE -ne 0) { throw "--register exited $LASTEXITCODE" }
        $manifest = Get-Content -Raw -LiteralPath $manifestPath | ConvertFrom-Json
        if ($manifest.name -cne 'com.cortexkit.cerebellum' -or
            $manifest.description -cne 'CortexKit Chrome bridge' -or
            $manifest.type -cne 'stdio' -or
            $manifest.allowed_origins.Count -ne 1 -or
            $manifest.allowed_origins[0] -cne 'chrome-extension://ffbopfgglnaaeofdlccenjbaclhhfemi/') {
            throw 'Unexpected native host manifest contents'
        }
        if ($manifest.path.StartsWith('\\?\') -or (Get-Item -LiteralPath $manifest.path).FullName -ne $exe.FullName) {
            throw "Unexpected host path: $($manifest.path)"
        }
        $registration = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey($key)
        if ($null -eq $registration) { throw 'Missing HKCU registration' }
        try {
            if ($registration.GetValueKind('') -ne [Microsoft.Win32.RegistryValueKind]::String -or
                $registration.GetValue('') -cne $manifestPath) { throw 'HKCU default REG_SZ does not point to the manifest' }
        } finally { $registration.Dispose() }
        $hash = (Get-FileHash -LiteralPath $manifestPath -Algorithm SHA256).Hash
        if ($attempt -eq 1) { $first = $hash }
        elseif ($hash -cne $first) { throw 'Second registration wrote different manifest bytes' }
    }

    Invoke-Unregister
    if ((Test-Path -LiteralPath $regPath) -or (Test-Path -LiteralPath $manifestPath)) {
        throw 'Our manifest and its dedicated key should be gone'
    }
    if (!(Test-Path -LiteralPath (Split-Path -Parent $manifestPath) -PathType Container)) {
        throw 'The manifest directory should stay'
    }
    Invoke-Unregister
    & $exe.FullName --register
    if ($LASTEXITCODE -ne 0 -or (Get-FileHash -LiteralPath $manifestPath -Algorithm SHA256).Hash -cne $first) {
        throw 'Registration did not restore the original manifest'
    }

    $manifest.path = Join-Path $scratch 'another-host.exe'
    $otherManifest = $manifest | ConvertTo-Json
    [System.IO.File]::WriteAllText($manifestPath, $otherManifest)
    Invoke-Unregister
    if ([System.IO.File]::ReadAllText($manifestPath) -cne $otherManifest -or
        (Get-Item -LiteralPath $regPath).GetValue('') -cne $manifestPath) {
        throw 'The manifest for another executable and its registry entry should stay'
    }

    # A missing manifest allows a retry to clean up the matching registry value.
    Remove-Item -LiteralPath $manifestPath
    Invoke-Unregister
    if (Test-Path -LiteralPath $regPath) { throw 'The retry left our registry entry behind' }

    foreach ($extra in 'value', 'subkey') {
        & $exe.FullName --register
        if ($LASTEXITCODE -ne 0) { throw "--register exited $LASTEXITCODE" }
        if ($extra -eq 'value') {
            New-ItemProperty -LiteralPath $regPath -Name 'other' -Value 'keep me' | Out-Null
        } else {
            New-Item -Path "$regPath\child" | Out-Null
        }
        Invoke-Unregister
        if ((Get-Item -LiteralPath $regPath).GetValueNames() -contains '' -or
            (Test-Path -LiteralPath $manifestPath)) {
            throw 'The default value and manifest should be gone'
        }
        if ($extra -eq 'value') {
            if ((Get-Item -LiteralPath $regPath).GetValue('other') -cne 'keep me') {
                throw 'The other value should stay'
            }
        } elseif (!(Test-Path -LiteralPath "$regPath\child")) {
            throw 'The child key should stay'
        }
        Remove-Item -LiteralPath $regPath -Recurse
    }

    & $exe.FullName --register
    if ($LASTEXITCODE -ne 0) { throw "--register exited $LASTEXITCODE" }
    $otherPath = Join-Path $scratch 'another-manifest.json'
    Set-Item -LiteralPath $regPath -Value $otherPath
    Invoke-Unregister
    if ((Get-Item -LiteralPath $regPath).GetValue('') -cne $otherPath -or
        (Test-Path -LiteralPath $manifestPath)) {
        throw 'Our manifest should be gone but the different registry value should stay'
    }
    Write-Output 'Windows registration and removal passed'
} finally {
    $env:LOCALAPPDATA = $oldAppData
    if (Test-Path -LiteralPath $regPath) { Remove-Item -LiteralPath $regPath -Recurse }
    if (Test-Path -LiteralPath $scratch) { Remove-Item -LiteralPath $scratch -Recurse }
}
