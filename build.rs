#[path = "build/icon.rs"]
mod icon;

fn resource() {
    use std::{env, fs, path::PathBuf, process::Command};
    println!("cargo:rerun-if-changed=build/icon.rs");
    println!("cargo:rerun-if-changed=build/app.rc");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    fs::write(out.join("app.ico"), icon::bytes()).unwrap();
    let rc = PathBuf::from("build/app.rc").canonicalize().unwrap();
    let sdk = env::var_os("WindowsSdkDir")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env::var_os("ProgramFiles(x86)").expect("Windows SDK"))
                .join("Windows Kits/10")
        });
    let compiler = fs::read_dir(sdk.join("bin"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|d| d.path().join("x64/rc.exe"))
        .filter(|p| p.is_file())
        .max()
        .unwrap_or_else(|| PathBuf::from("rc.exe"));
    let status = Command::new(compiler)
        .current_dir(&out)
        .args(["/nologo", "/fo", "app.res"])
        .arg(rc)
        .status()
        .expect("Install the Microsoft Windows 10 or 11 SDK");
    assert!(status.success(), "Windows resource compilation failed");
    println!(
        "cargo:rustc-link-arg-bins={}",
        out.join("app.res").display()
    );
}

fn main() {
    resource();
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=app.manifest");
    println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
    println!("cargo:rustc-link-arg-bins=/MANIFESTINPUT:app.manifest");

    // Keep all ordinary Win32 calls in windows-sys. Only project the required COM / WinRT APIs.
    windows_bindgen::builder().filters([
        "D3D11CreateDevice", "D3D11_CREATE_DEVICE_BGRA_SUPPORT", "D3D11_SDK_VERSION",
        "D3D_DRIVER_TYPE_HARDWARE", "D3D_DRIVER_TYPE_WARP", "IDXGIDevice::{}",
        "D2D1CreateDevice", "DCompositionCreateDevice2",
        "IDCompositionDesktopDevice::CreateTargetForHwnd",
        "IDCompositionDevice2::{Commit,CreateVisual,CreateSurface,WaitForCommitCompletion}",
        "IDCompositionTarget::SetRoot",
        "IDCompositionVisual::{SetTransform,SetContent,SetBitmapInterpolationMode}",
        "IDCompositionSurface::{BeginDraw,EndDraw}",
        "DCOMPOSITION_BITMAP_INTERPOLATION_MODE_LINEAR",
        "ID2D1Device::CreateDeviceContext", "D2D1_DEVICE_CONTEXT_OPTIONS_NONE",
        "ID2D1RenderTarget::{SetTransform,SetDpi,Clear,BeginDraw,EndDraw,CreateBitmap}",
        "ID2D1DeviceContext::{DrawBitmap,CreateBitmap,SetTarget}",
        "ID2D1Bitmap1::{Map,Unmap}", "ID2D1Bitmap::CopyFromBitmap",
        "D2D1_MAP_OPTIONS_READ", "D2D1_BITMAP_OPTIONS_CPU_READ", "D2D1_BITMAP_OPTIONS_CANNOT_DRAW",
        "D2D1_BITMAP_OPTIONS_TARGET","D2D1_SVG_ATTRIBUTE_STRING_TYPE_SVG",
        "ID2D1DeviceContext5::{CreateSvgDocument,DrawSvgDocument}",
        "ID2D1SvgDocument::GetRoot", "ID2D1SvgElement::{SetAttributeValue,GetAttributeValue,HasChildren}",
        "D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC", "D2D1_ALPHA_MODE_PREMULTIPLIED",
        "DXGI_FORMAT_B8G8R8A8_UNORM", "DXGI_ALPHA_MODE_PREMULTIPLIED",
        "SHCreateMemStream", "RoInitialize", "RoUninitialize", "RO_INIT_MULTITHREADED",
        "SHGetPropertyStoreForWindow", "IPropertyStore::{GetValue,SetValue}",
        "PKEY_AppUserModel_ID", "PropVariantToString", "PropVariantClear", "VT_LPWSTR",
        "SHGetKnownFolderItem", "FOLDERID_AppsFolder", "BHID_EnumItems", "SIGDN_NORMALDISPLAY",
        "IShellItem::{BindToHandler,GetDisplayName}", "IShellItem2::GetString",
        "IEnumShellItems::Next", "PKEY_Link_TargetParsingPath",
        "IShellLinkW::GetPath", "IPersistFile::Load", "ShellLink", "SLGP_RAWPATH",
        "GlobalSystemMediaTransportControlsSessionManager::{RequestAsync,GetSessions,SessionsChanged}",
        "GlobalSystemMediaTransportControlsSession::{SourceAppUserModelId,GetPlaybackInfo,PlaybackInfoChanged,MediaPropertiesChanged,TryGetMediaPropertiesAsync}",
        "GlobalSystemMediaTransportControlsSessionMediaProperties::PlaybackType",
        "GlobalSystemMediaTransportControlsSessionPlaybackInfo::{PlaybackStatus,PlaybackType}",
        "GlobalSystemMediaTransportControlsSessionPlaybackStatus", "MediaPlaybackType",
        "IReference::Value",
    ]).write();

    // Only the opt-in integration test publishes a temporary, silent session.
    // The application has no player, transport controls, or access to titles.
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    windows_bindgen::builder().filters([
        "ISystemMediaTransportControlsInterop::GetForWindow",
        "SystemMediaTransportControls::{IsEnabled,PlaybackStatus,IsPlayEnabled,IsPauseEnabled,DisplayUpdater}",
        "SystemMediaTransportControlsDisplayUpdater::{Type,Update,VideoProperties,MusicProperties}",
        "VideoDisplayProperties::Title", "MusicDisplayProperties::Title",
        "MediaPlaybackStatus", "MediaPlaybackType",
    ]).output(out.join("test-session.rs")).write();
}
