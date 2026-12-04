use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::core::{PCSTR, s};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Compiler {
    System,
    Dxc,
}

pub(crate) fn compile_compute(name: &str, source: &str) -> windows::core::Result<Vec<u8>> {
    compile_compute_by(name, source).map(|(code, _)| code)
}

pub(crate) fn compile_compute_by(
    name: &str,
    source: &str,
) -> windows::core::Result<(Vec<u8>, Compiler)> {
    match system_compile(name, source) {
        Ok(code) => Ok((code, Compiler::System)),
        Err((e, messages)) => {
            tracing::info!(
                error = %e,
                "{name}: the system's HLSL compiler refused it ({}); trying DXC",
                messages.trim()
            );
            match dxc_compile(name, source) {
                Ok(code) => {
                    tracing::info!("{name}: compiled by DXC");
                    Ok((code, Compiler::Dxc))
                }
                Err(e) => {
                    tracing::warn!(error = %e, "{name}: DXC failed too (LEILA_DXC names dxcompiler.dll or its folder)");
                    Err(e)
                }
            }
        }
    }
}

pub(crate) fn compile_for(name: &str, source: &str, entry: &str, target: &str) -> windows::core::Result<Vec<u8>> {
    match system_compile_for(name, source, entry, target) {
        Ok(code) => Ok(code),
        Err((e, messages)) => {
            tracing::info!(error = %e, "{name} ({entry}, {target}): the system's HLSL compiler refused it ({}); trying DXC", messages.trim());
            let six = target.replacen("_5_1", "_6_0", 1).replacen("_5_0", "_6_0", 1);
            match dxc_compile_for(name, source, entry, &six) {
                Ok(code) => {
                    tracing::info!("{name} ({entry}): compiled by DXC as {six}");
                    Ok(code)
                }
                Err(e) => {
                    tracing::warn!(error = %e, "{name} ({entry}): DXC failed too (LEILA_DXC names dxcompiler.dll or its folder)");
                    Err(e)
                }
            }
        }
    }
}

pub(crate) fn blob(bytes: &[u8]) -> windows::core::Result<ID3DBlob> {
    unsafe {
        let blob = windows::Win32::Graphics::Direct3D::Fxc::D3DCreateBlob(bytes.len())?;
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), blob.GetBufferPointer().cast::<u8>(), bytes.len());
        Ok(blob)
    }
}

pub(crate) fn system_compile(
    name: &str,
    source: &str,
) -> Result<Vec<u8>, (windows::core::Error, String)> {
    system_compile_for(name, source, "main", "cs_5_1")
}

fn system_compile_for(
    name: &str,
    source: &str,
    entry: &str,
    target: &str,
) -> Result<Vec<u8>, (windows::core::Error, String)> {
    let cname = std::ffi::CString::new(name).unwrap_or_default();
    let centry = std::ffi::CString::new(entry).unwrap_or_default();
    let ctarget = std::ffi::CString::new(target).unwrap_or_default();
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    let compiled = unsafe {
        D3DCompile(
            source.as_ptr().cast(),
            source.len(),
            PCSTR(cname.as_ptr().cast()),
            None,
            None,
            PCSTR(centry.as_ptr().cast()),
            PCSTR(ctarget.as_ptr().cast()),
            0,
            0,
            &mut code,
            Some(&mut errors),
        )
    };
    let messages = || {
        errors
            .as_ref()
            .map(|b| {
                String::from_utf8_lossy(blob_bytes(b))
                    .trim_end_matches('\0')
                    .to_owned()
            })
            .unwrap_or_default()
    };
    if let Err(e) = compiled {
        return Err((e, messages()));
    }
    let code = code
        .as_ref()
        .map(|c| blob_bytes(c).to_vec())
        .ok_or_else(|| (windows::core::Error::empty(), messages()))?;
    if declares_root_signature(source, entry) && !parts(&code).any(|p| &p == b"RTS0") {
        return Err((
            windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL),
            "its code holds no root signature: the compiler left out [RootSignature]".to_owned(),
        ));
    }
    Ok(code)
}

fn parts(code: &[u8]) -> impl Iterator<Item = [u8; 4]> + '_ {
    let word = |at: usize| -> Option<usize> { Some(u32::from_le_bytes(code.get(at..at + 4)?.try_into().ok()?) as usize) };
    let count = if code.starts_with(b"DXBC") { word(28).unwrap_or(0) } else { 0 };
    (0..count.min(64)).filter_map(move |i| {
        let at = word(32 + 4 * i)?;
        code.get(at..at + 4)?.try_into().ok()
    })
}

pub(crate) fn is_dxil(code: &[u8]) -> bool {
    parts(code).any(|p| &p == b"DXIL")
}

fn declares_root_signature(source: &str, entry: &str) -> bool {
    source.match_indices("[RootSignature").any(|(at, _)| {
        let head = &source[at..];
        let head = &head[..head.find('{').unwrap_or(head.len())];
        head.split(|c: char| !(c.is_alphanumeric() || c == '_')).any(|word| word == entry)
    })
}

fn blob_bytes(blob: &ID3DBlob) -> &[u8] {
    unsafe {
        std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize())
    }
}

fn dxc_library() -> windows::core::Result<windows::Win32::Foundation::HMODULE> {
    use windows::Win32::System::LibraryLoader::{
        LOAD_LIBRARY_SEARCH_APPLICATION_DIR, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
        LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    };
    use windows::core::{HSTRING, w};
    let mut paths: Vec<std::path::PathBuf> = Vec::new();
    if let Some(p) = std::env::var_os("LEILA_DXC").map(std::path::PathBuf::from) {
        paths.push(if p.is_dir() {
            p.join("dxcompiler.dll")
        } else {
            p
        });
    }
    if let Some(dir) = leila_shader::emit::validator::Validator::default_path()
        .and_then(|p| p.parent().map(std::path::Path::to_path_buf))
    {
        paths.push(dir.join("dxcompiler.dll"));
    }
    for path in paths.iter().filter(|p| p.is_file()) {
        if let Ok(m) = unsafe {
            LoadLibraryExW(
                &HSTRING::from(path.as_path()),
                None,
                LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
            )
        } {
            return Ok(m);
        }
    }
    unsafe {
        LoadLibraryExW(
            w!("dxcompiler.dll"),
            None,
            LOAD_LIBRARY_SEARCH_APPLICATION_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
    }
}

pub(crate) fn dxc_compile(name: &str, source: &str) -> windows::core::Result<Vec<u8>> {
    dxc_compile_for(name, source, "main", "cs_6_0")
}

pub(crate) fn dxc_compile_for(name: &str, source: &str, entry: &str, target: &str) -> windows::core::Result<Vec<u8>> {
    use windows::Win32::Graphics::Direct3D::Dxc::{
        CLSID_DxcCompiler, DXC_CP_UTF8, DxcBuffer, IDxcCompiler3, IDxcResult,
    };
    use windows::Win32::System::LibraryLoader::GetProcAddress;
    use windows::core::{Interface, PCWSTR, w};
    type Create = unsafe extern "system" fn(
        *const windows::core::GUID,
        *const windows::core::GUID,
        *mut *mut std::ffi::c_void,
    ) -> windows::core::HRESULT;
    unsafe {
        let library = dxc_library()?;
        let create: Create = std::mem::transmute(
            GetProcAddress(library, s!("DxcCreateInstance"))
                .ok_or_else(windows::core::Error::from_thread)?,
        );
        let mut raw = std::ptr::null_mut();
        create(&CLSID_DxcCompiler, &IDxcCompiler3::IID, &mut raw).ok()?;
        let compiler = IDxcCompiler3::from_raw(raw);
        let buffer = DxcBuffer {
            Ptr: source.as_ptr().cast(),
            Size: source.len(),
            Encoding: DXC_CP_UTF8.0,
        };
        let (target, entry) = (windows::core::HSTRING::from(target), windows::core::HSTRING::from(entry));
        let arguments = [w!("-T"), PCWSTR(target.as_ptr()), w!("-E"), PCWSTR(entry.as_ptr()), w!("-O3")];
        let result: IDxcResult = compiler.Compile(&buffer, Some(&arguments), None)?;
        if let Err(e) = result.GetStatus()?.ok() {
            if let Ok(errors) = result.GetErrorBuffer() {
                let text = std::slice::from_raw_parts(
                    errors.GetBufferPointer().cast::<u8>(),
                    errors.GetBufferSize(),
                );
                tracing::warn!("{name}: DXC: {}", String::from_utf8_lossy(text).trim());
            }
            return Err(e);
        }
        let blob = result.GetResult()?;
        Ok(
            std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize())
                .to_vec(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROBE: &str = r#"
        RWByteAddressBuffer b : register(u0);
        [RootSignature("UAV(u0)")]
        [numthreads(1, 1, 1)]
        void main() { b.Store(0, b.Load(0)); }
    "#;

    #[test]
    fn a_root_signature_is_declared_for_its_function() {
        assert!(declares_root_signature(PROBE, "main"));
        assert!(!declares_root_signature(PROBE, "other"));
        let two = "float4 corner() : SV_Position { return 0; }\n[RootSignature(RS)]\nfloat plane() : SV_Depth { return 0; }";
        assert!(declares_root_signature(two, "plane"));
        assert!(!declares_root_signature(two, "corner"));
    }

    #[test]
    fn compiled_code_holds_its_root_signature() {
        if let Ok(code) = compile_compute("probe", PROBE) {
            assert!(parts(&code).any(|p| &p == b"RTS0"));
        }
        assert_eq!(parts(b"not a container").count(), 0);
    }

    #[test]
    fn raw_buffer_shader_compiles_with_a_fallback() {
        let system = system_compile("probe", PROBE);
        let dxc = dxc_compile("probe", PROBE);
        for code in [system.as_ref().ok(), dxc.as_ref().ok()]
            .into_iter()
            .flatten()
        {
            assert_eq!(&code[..4], b"DXBC");
        }
        if system.is_ok() || dxc.is_ok() {
            assert_eq!(&compile_compute("probe", PROBE).unwrap()[..4], b"DXBC");
        } else {
            assert!(compile_compute("probe", PROBE).is_err());
        }
    }
}
