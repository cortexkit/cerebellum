param([switch] $ReleaseTests, [switch] $StartupDiagnostics, [switch] $FramePrivacy, [switch] $InputOriginProbe, [switch] $ClockStepProbe, [switch] $ClockSlewProbe)
$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -cne 'true' -or $env:RUNNER_ENVIRONMENT -cne 'github-hosted' -or !$IsWindows) {
    throw 'Run the browser image suite on a disposable GitHub-hosted runner.'
}

function Set-FixtureChrome {
    $chrome = @( ${env:ProgramFiles}, ${env:ProgramFiles(x86)} ) | Where-Object { $_ } | ForEach-Object {
        Join-Path $_ 'Google\Chrome\Application\chrome.exe'
    } | Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
    if (!$chrome) { throw 'Chrome Stable must be installed machine-wide.' }
    $env:CK_IMAGE_TEST_WINDOWS_CHROME = $chrome
    $version = (Get-Item -LiteralPath $chrome).VersionInfo
    $env:CK_IMAGE_TEST_WINDOWS_CHROME_VERSION = $version.ProductVersion
    Write-Host "Chrome Stable: $chrome (product version $($version.ProductVersion), file version $($version.FileVersion))"
}

if ($InputOriginProbe) {
    Set-FixtureChrome
    python -B (Join-Path $PSScriptRoot 'extension-session.py') --input-origin-probe $env:CK_IMAGE_TEST_WINDOWS_CHROME
    if ($LASTEXITCODE -ne 0) { throw "Windows Chrome input origin probe failed (exit $LASTEXITCODE)." }
    return
}

if ($ClockStepProbe) {
    # Steps this runner's system clock; the workflow runs it last.
    Set-FixtureChrome
    python -B (Join-Path $PSScriptRoot 'extension-session.py') --clock-step-probe $env:CK_IMAGE_TEST_WINDOWS_CHROME
    if ($LASTEXITCODE -ne 0) { throw "Windows Chrome clock step probe failed (exit $LASTEXITCODE)." }
    return
}

if ($ClockSlewProbe) {
    # Slews the clock on this disposable runner, not on the operator's computer.
    Set-FixtureChrome
    python -B (Join-Path $PSScriptRoot 'extension-session.py') --clock-slew-probe $env:CK_IMAGE_TEST_WINDOWS_CHROME
    if ($LASTEXITCODE -ne 0) { throw "Windows Chrome clock slew probe failed (exit $LASTEXITCODE)." }
    return
}

if ($StartupDiagnostics) {
    Set-FixtureChrome
    cargo test --locked --release -p cerebellum-native-host --features bridge-test-identities `
        --test real_browser_ci windows::chrome_startup_diagnostics -- --ignored --exact --nocapture
    if ($LASTEXITCODE -ne 0) { throw "Windows Chrome startup diagnostic test failed to run (exit $LASTEXITCODE)." }
    return
}

# The test program $Program of a package, or its library's own tests without one.
function Get-OptimizedTests([string] $Package, [string] $Program) {
    # Keep these programs separate from the server we sign below.
    $kind = $Program ? 'test' : 'lib'
    $name = $Program ? $Program : $Package.Replace('-', '_')
    $selected = $Program ? @('--test', $Program) : @('--lib')
    $messages = @(cargo test --locked --profile test-optimized -p $Package @selected --no-run --message-format=json-render-diagnostics)
    if ($LASTEXITCODE -ne 0) { throw "Could not compile the tests $name of $Package." }
    $artifacts = @($messages | ForEach-Object { ConvertFrom-Json $_ } | Where-Object {
        $_.reason -eq 'compiler-artifact' -and $_.target.name -ceq $name -and $_.profile.test -and $_.executable
    })
    if ($artifacts.Count -ne 1) { throw "Expected one test executable $name of $Package." }
    $artifact = $artifacts[0]
    $path = [System.IO.FileInfo]::new($artifact.executable)
    # Cargo places this executable under build/<crate>/<hash>/out in the
    # profile directory. Check the profile, not Cargo's internal layout.
    $target = [System.IO.DirectoryInfo]::new($env:CARGO_TARGET_DIR)
    $relative = [System.IO.Path]::GetRelativePath($target.FullName, $path.FullName)
    if (!$artifact.profile.test -or $artifact.profile.opt_level -cne '0' -or
        $artifact.profile.debug_assertions -ne $false -or $artifact.target.kind -cnotcontains $kind -or
        !$path.Exists -or !$relative.StartsWith('test-optimized\', [StringComparison]::Ordinal)) {
        throw "Not the $name executable in the test-optimized profile: $relative, $($artifact.profile | ConvertTo-Json -Compress)"
    }
    return $path.FullName
}

if ($FramePrivacy) {
    Set-FixtureChrome
    $frameScratch = Join-Path $env:RUNNER_TEMP "ck-frame-privacy-$([Guid]::NewGuid())"
    $null = New-Item -ItemType Directory -Path $frameScratch
    try {
        $env:CK_FRAME_MASK_FIXTURE = Join-Path $frameScratch 'frames.json'
        node --test (Join-Path $PSScriptRoot 'frame-privacy.mjs')
        if ($LASTEXITCODE -ne 0) { throw "Windows Chrome frame privacy fixture failed (exit $LASTEXITCODE)." }
        $cases = @(
            'person::frame_privacy::unapproved_frame_pixels_are_blank_in_the_viewport_and_region'
            'person::frame_privacy::whole_capture_blackout_covers_a_panned_scaled_viewport_and_region'
            'person::image_frames::chromes_webp_at_quality_100_is_lossless_and_leaves_as_it_is'
        )
        # Build once. A renamed or ignored test must not turn a filter into a green no-op.
        $browserTests = Get-OptimizedTests 'cerebellum' 'browsers'
        & $browserTests --exact --color never --test-threads=1 @cases |
            Tee-Object -Variable results
        if ($LASTEXITCODE -ne 0) { throw "Windows Chrome mask verification failed (exit $LASTEXITCODE)." }
        foreach ($case in $cases) {
            if ($results -cnotcontains "test $case ... ok") { throw "Missing successful mask check: $case" }
        }
    } finally {
        Remove-Item -LiteralPath $frameScratch -Recurse -Force
    }
    return
}

$scratch = Join-Path $env:RUNNER_TEMP "ck-real-browser-$([Guid]::NewGuid())"
$null = New-Item -ItemType Directory -Path $scratch
$daemon = $null

# With JSON messages, cargo's own output doesn't say what the compiler found.
function Write-CompilerErrors($Messages) {
    $Messages | ForEach-Object { ConvertFrom-Json $_ } | Where-Object {
        $_.reason -eq 'compiler-message' -and $_.message.level -eq 'error'
    } | ForEach-Object { [Console]::Error.WriteLine($_.message.rendered) }
}

function Find-CargoExecutable($Messages, [string] $Name) {
    $executables = @($Messages | ForEach-Object { ConvertFrom-Json $_ } | Where-Object {
        $_.reason -eq 'compiler-artifact' -and $_.target.name -eq $Name -and $_.executable
    } | Select-Object -ExpandProperty executable)
    if ($executables.Count -ne 1) { throw "Expected one executable for $Name." }
    return $executables[0]
}

try {
    if (!$ReleaseTests) {
    $csc = Join-Path ([Environment]::SystemDirectory) '..\Microsoft.NET\Framework64\v4.0.30319\csc.exe'
    $env:CK_IMAGE_TEST_WINDOWS_LAUNCHER = Join-Path $scratch 'parent-fixture.exe'
    & $csc /nologo /target:exe "/out:$env:CK_IMAGE_TEST_WINDOWS_LAUNCHER" (Join-Path $PSScriptRoot 'windows-parent.cs')
    if ($LASTEXITCODE -ne 0) { throw "Could not build the Windows parent fixture (exit $LASTEXITCODE)." }

    $env:CK_IMAGE_TEST_WINDOWS_CMD = Join-Path ([Environment]::SystemDirectory) 'cmd.exe'
    Set-FixtureChrome

    cargo test --locked --release -p cerebellum-native-host --features bridge-test-identities `
        --test real_browser_ci windows:: -- --ignored --skip windows::fixture_entry `
        --skip windows::chrome_startup_diagnostics --nocapture --test-threads=1
    if ($LASTEXITCODE -ne 0) { throw "Windows browser predicate tests failed (exit $LASTEXITCODE)." }
    cargo test --locked --release -p cerebellum-windows --lib named_pipe::tests::
    if ($LASTEXITCODE -ne 0) { throw "Windows pipe reading tests failed (exit $LASTEXITCODE)." }
    return
    }

    # These tests need the test root key, which ordinary test runs don't contain.
    cargo test --locked --release -p cerebellum-bridge-protocol --features bridge-test-identities
    if ($LASTEXITCODE -ne 0) { throw "Peer trust tests failed (exit $LASTEXITCODE)." }
    $artifacts = cargo build --locked --release -p cerebellum-bridge-protocol --features bridge-test-identities `
        --bin peer-trailer --message-format=json
    if ($LASTEXITCODE -ne 0) {
        $code = $LASTEXITCODE
        Write-CompilerErrors $artifacts
        throw "Could not build peer-trailer (exit $code)."
    }
    $env:CK_IMAGE_TEST_TRAILER = Find-CargoExecutable $artifacts 'peer-trailer'

    Set-FixtureChrome
    $artifacts = cargo build --locked --release -p cerebellum-native-host --no-default-features `
        --bin ck-cerebellum-native-host --message-format=json
    if ($LASTEXITCODE -ne 0) {
        $code = $LASTEXITCODE
        Write-CompilerErrors $artifacts
        throw "Could not build the host without fixture diagnostics (exit $code)."
    }
    $plainHost = Find-CargoExecutable $artifacts 'ck-cerebellum-native-host'
    $extensionFixture = Join-Path $PSScriptRoot 'extension-session.py'
    python $extensionFixture --scan-release $plainHost
    if ($LASTEXITCODE -ne 0) { throw "Release host diagnostics scan failed (exit $LASTEXITCODE)." }

    $artifacts = cargo test --locked --release -p cerebellum-native-host --features bridge-test-identities `
        --test real_browser_ci --no-run --message-format=json
    if ($LASTEXITCODE -ne 0) {
        $code = $LASTEXITCODE
        Write-CompilerErrors $artifacts
        throw "Could not build the release host fixtures (exit $code)."
    }
    $hostImage = Find-CargoExecutable $artifacts 'ck-cerebellum-native-host'

    $artifacts = cargo test --locked --release -p cerebellum --features bridge-test-identities `
        --test bridge_peer_ci --no-run --message-format=json
    if ($LASTEXITCODE -ne 0) {
        $code = $LASTEXITCODE
        Write-CompilerErrors $artifacts
        throw "Could not build the scratch Subc daemon fixture (exit $code)."
    }
    $testExe = Find-CargoExecutable $artifacts 'bridge_peer_ci'
    $server = Find-CargoExecutable $artifacts 'ck-cerebellum'
    $env:CK_BRIDGE_CI_COORD = $scratch
    # The daemon and the host accept each other only from one folder, under these
    # names, and only if no other account can write to it.
    $install = Join-Path $scratch 'install'
    $null = New-Item -ItemType Directory -Path $install
    icacls $install /inheritance:r /grant:r "*$([Security.Principal.WindowsIdentity]::GetCurrent().User.Value):(OI)(CI)F"
    if ($LASTEXITCODE -ne 0) { throw "Could not protect the install folder (exit $LASTEXITCODE)." }
    $env:CK_BRIDGE_CI_SERVER = Join-Path $install 'ckdev-cerebellum.exe'
    Copy-Item -LiteralPath $server -Destination $env:CK_BRIDGE_CI_SERVER
    & $env:CK_IMAGE_TEST_TRAILER test-sign $env:CK_BRIDGE_CI_SERVER cerebellum x86_64-pc-windows-msvc
    if ($LASTEXITCODE -ne 0) { throw "Could not sign the release daemon fixture (exit $LASTEXITCODE)." }
    & $env:CK_IMAGE_TEST_TRAILER test-key-list (Join-Path $scratch 'data')
    if ($LASTEXITCODE -ne 0) { throw "Could not store the test key list (exit $LASTEXITCODE)." }

    $unitTests = Get-OptimizedTests 'cerebellum-chrome'
    $pipeSuite = 'user_browser_bridge::windows::tests::'
    & $unitTests $pipeSuite --color never | Tee-Object -Variable pipeResults
    if ($LASTEXITCODE -ne 0) { throw "Windows bridge pipe tests failed (exit $LASTEXITCODE)." }
    foreach ($case in @(
        'largest_windows_host_hello_fits_with_fourfold_headroom'
        'unbound_gate_never_builds_endpoint'
        'occupied_pipe_name_fails_closed'
        'replacement_is_open_before_the_connected_instance_is_handed_off'
        'ten_concurrent_busy_clients_all_reach_the_listener'
        'ninth_connected_client_waits_for_one_of_eight_session_slots'
        'client_created_after_timestamp_is_refused'
        'unsigned_client_is_refused_before_sending_hello'
        'named_pipe_uses_common_frame_admission_and_session_shutdown'
        'oversized_hello_is_refused_from_the_prefix_without_waiting_for_a_body'
    )) {
        if ($pipeResults -cnotcontains "test $pipeSuite$case ... ok") { throw "Missing successful pipe check: $case" }
    }

    $daemonOutput = Join-Path $scratch 'daemon.out'
    $daemonError = Join-Path $scratch 'daemon.err'
    $daemon = Start-Process -FilePath $testExe -ArgumentList '--exact', 'scratch_subc_serves_the_signed_bridge', '--nocapture' `
        -PassThru -NoNewWindow -RedirectStandardOutput $daemonOutput -RedirectStandardError $daemonError
    cargo test --locked --release -p cerebellum-native-host --features bridge-test-identities `
        --test real_browser_ci release_sessions::signed_release -- --ignored --nocapture --test-threads=1
    if ($LASTEXITCODE -ne 0) { throw "Windows signed release process tests failed (exit $LASTEXITCODE)." }
    Write-Host 'Windows signed release process tests exited 0.'
} catch {
    # Print the primary failure before cleanup can raise another exception.
    [Console]::Error.WriteLine("Windows real-browser fixture failed: $_")
    throw
} finally {
    $daemonCode = 0
    $daemonTimedOut = $false
    if ($daemon) {
        $null = New-Item -ItemType File -Path (Join-Path $scratch 'stop') -Force
        if (!$daemon.WaitForExit(35000)) {
            $daemonTimedOut = $true
            [Console]::Error.WriteLine("Scratch Subc daemon PID $($daemon.Id) did not stop within 35 seconds; killing it.")
            $daemon.Kill($true)
            $daemon.WaitForExit()
        }
        $daemonCode = $daemon.ExitCode
        Write-Host "Scratch Subc daemon PID $($daemon.Id) exited $daemonCode."
        $daemon.Dispose()
        Get-Content -LiteralPath $daemonOutput, $daemonError
    }
    Remove-Item -LiteralPath $scratch -Recurse -Force
    if ($daemonTimedOut) { throw 'The scratch Subc daemon timed out during shutdown.' }
    if ($daemonCode -ne 0) { throw "The scratch Subc daemon failed (exit $daemonCode)." }
}

# Chrome Stable removed --load-extension in branded builds. The private CDP
# pipe installs the unchanged unpacked tree, then the extension starts itself.
python $extensionFixture cdp $env:CK_IMAGE_TEST_WINDOWS_CHROME $env:CK_IMAGE_TEST_TRAILER `
    $hostImage $testExe (Join-Path $PWD 'extension')
if ($LASTEXITCODE -ne 0) { throw "Chrome extension handoff failed (exit $LASTEXITCODE)." }
