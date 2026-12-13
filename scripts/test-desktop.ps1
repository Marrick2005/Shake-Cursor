# Opt-in interactive checks. A tile and panel appear; the pointer briefly enlarges.
# Uses temporary settings and a silent test session. No system-wide input injection.
[CmdletBinding()]
param([switch]$Offline)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$oldHome = $env:CARGO_HOME
$oldPath = $env:Path
Push-Location -LiteralPath $root
try {
    if (Get-Process -Name 'ShakeCursor' -ErrorAction SilentlyContinue) {
        throw 'Please exit ShakeCursor from its tray first. This script never stops other instances.'
    }
    $env:CARGO_HOME = Join-Path $root '.cargo-local'
    if (-not (Get-Command cargo.exe -ErrorAction SilentlyContinue)) {
        $env:Path = (Join-Path $HOME '.cargo\bin') + ';' + $env:Path
    }
    $flags = @('--locked', '--release')
    if ($Offline) { $flags += '--offline' }
    cargo.exe build @flags
    if ($LASTEXITCODE -ne 0) { throw 'Release build failed.' }
    $cases = @(
        'art::tests::cursor_profile'
        'art::tests::installed_aero_scheme'
        'engine::desktop_test::timed_gesture_drag_and_screenshot'
        'guard::tests::stalled_parent_recovery'
        'media::tests::can_connect_to_media_manager'
        'media::desktop_test::own_video_play_pause_resume_and_close'
        'overlay::desktop_test::composition_visibility_and_recovery'
        'overlay::desktop_test::startup_stages'
        'platform::tests::startup_round_trip_in_disposable_key'
        'policy::desktop_test::selection_window_lifetime'
        'programs::tests::desktop_library'
        'ui::tests::render_pages'
        'ui::desktop_test::release_round_trip'
    )
    cargo.exe test @flags -- @cases --ignored --exact --nocapture --test-threads=1
    if ($LASTEXITCODE -ne 0) { throw 'A desktop check failed.' }
} finally {
    $env:CARGO_HOME = $oldHome
    $env:Path = $oldPath
    Pop-Location
}
