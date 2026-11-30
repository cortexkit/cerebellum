param(
    [Parameter(Mandatory)][ValidateSet('Start', 'Serve', 'RemoveTrust')][string]$Mode,
    [string]$SourcePath
)

$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -cne 'true' -or $env:CI -cne 'true' -or -not $env:RUNNER_TEMP) {
    throw 'The capture-login HTTPS fixture is restricted to hosted GitHub Actions'
}
if ($Mode -ne 'RemoveTrust' -and $env:CK_WINDOWS_BROWSER_HEADFUL_CI -cne '1') {
    throw 'The capture-login HTTPS listener requires the headful phase'
}

$directory = Join-Path $env:RUNNER_TEMP 'cerebellum-capture-https-fixture'
$caRecord = Join-Path $directory 'ca.thumbprint'
$leafRecord = Join-Path $directory 'leaf.thumbprint'
$leaf = $null
$ready = Join-Path $directory 'ready'
$signIn = Join-Path $directory 'synthetic-sign-in'

function Read-Thumbprint($record) {
    $thumbprint = (Get-Content -LiteralPath $record -Raw).Trim()
    if ($thumbprint -cnotmatch '^[0-9A-F]{40}$') { throw 'Invalid capture fixture thumbprint' }
    return $thumbprint
}

switch ($Mode) {
    Start {
        $source = Join-Path $PSScriptRoot 'windows-capture-login-https.cs'
        New-Item -ItemType Directory -Path $directory | Out-Null
        $expires = (Get-Date).AddMinutes(30)
        $nonce = [Guid]::NewGuid().ToString('N')
        $ca = New-SelfSignedCertificate -Type Custom -Subject "CN=Cerebellum capture test-only CA $nonce" `
            -KeyAlgorithm RSA -KeyLength 2048 -HashAlgorithm SHA256 -KeyUsage CertSign,CRLSign `
            -TextExtension '2.5.29.19={critical}{text}ca=1&pathlength=0' `
            -CertStoreLocation Cert:\LocalMachine\My -NotAfter $expires
        Set-Content -LiteralPath $caRecord -Value $ca.Thumbprint
        $leaf = New-SelfSignedCertificate -Type Custom -Signer $ca `
            -Subject "CN=Cerebellum capture test-only HTTPS $nonce" -KeyAlgorithm RSA -KeyLength 2048 `
            -HashAlgorithm SHA256 -KeyUsage DigitalSignature,KeyEncipherment `
            -TextExtension @('2.5.29.17={text}IPAddress=127.0.0.1', '2.5.29.37={text}1.3.6.1.5.5.7.3.1') `
            -CertStoreLocation Cert:\LocalMachine\My -NotAfter $expires
        Set-Content -LiteralPath $leafRecord -Value $leaf.Thumbprint
        $caFile = Join-Path $directory 'fixture-ca.cer'
        Export-Certificate -Cert $ca -FilePath $caFile | Out-Null
        Import-Certificate -FilePath $caFile -CertStoreLocation Cert:\LocalMachine\Root | Out-Null
        $env:CK_WINDOWS_CAPTURE_SIGN_IN = $signIn
        # A file-backed job executes the script text without its script directory.
        $job = Start-Job -FilePath $PSCommandPath -ArgumentList @('Serve', $source)
        try {
            $deadline = [DateTime]::UtcNow.AddSeconds(30)
            while (-not (Test-Path -LiteralPath $ready -PathType Leaf)) {
                if ($job.State -in 'Completed', 'Failed', 'Stopped' -or [DateTime]::UtcNow -ge $deadline) {
                    Receive-Job -Job $job -ErrorAction Continue | Out-Host
                    throw "The capture-login HTTPS listener did not become ready (job state: $($job.State))"
                }
                Start-Sleep -Milliseconds 100
            }
            return $job
        } catch {
            Remove-Job -Job $job -Force
            throw
        }
    }
    Serve {
        if ([string]::IsNullOrWhiteSpace($SourcePath) -or -not [IO.Path]::IsPathFullyQualified($SourcePath)) {
            throw 'The capture-login HTTPS listener requires an absolute source path'
        }
        $thumbprint = Read-Thumbprint $leafRecord
        $leaf = Get-Item -LiteralPath "Cert:\LocalMachine\My\$thumbprint"
        Add-Type -LiteralPath $SourcePath
        [CaptureLoginHttpsFixture]::Run($leaf, $ready, $signIn)
    }
    RemoveTrust {
        if (Test-Path -LiteralPath $caRecord -PathType Leaf) {
            $thumbprint = Read-Thumbprint $caRecord
            $root = "Cert:\LocalMachine\Root\$thumbprint"
            if (Test-Path -LiteralPath $root) {
                Remove-Item -LiteralPath $root
                if (Test-Path -LiteralPath $root) { throw 'Capture fixture root remains trusted' }
                Write-Host "Removed capture fixture test-only CA $thumbprint from LocalMachine Root"
            }
            Remove-Item -LiteralPath "Cert:\LocalMachine\My\$thumbprint" -DeleteKey
        }
        if (Test-Path -LiteralPath $leafRecord -PathType Leaf) {
            $thumbprint = Read-Thumbprint $leafRecord
            Remove-Item -LiteralPath "Cert:\LocalMachine\My\$thumbprint" -DeleteKey
        }
        if (Test-Path -LiteralPath $directory) { Remove-Item -LiteralPath $directory -Recurse }
    }
}
