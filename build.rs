fn main() {
    slint_build::compile("ui-slint/main.slint").expect("Chasm desktop UI failed to compile");
    println!("cargo:rerun-if-changed=ui-slint/icons/app.ico");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        let path = std::path::Path::new(&std::env::var("OUT_DIR").unwrap()).join("chasm-icon.res");
        std::fs::write(&path, icon_resource(&std::fs::read("ui-slint/icons/app.ico").unwrap())).unwrap();
        println!("cargo:rustc-link-arg-bins={}", path.display());
    }
}

/// The .ico as a compiled Win32 resource, which link.exe accepts directly.
/// Explorer and the taskbar read the program icon from it.
fn icon_resource(ico: &[u8]) -> Vec<u8> {
    fn entry(out: &mut Vec<u8>, kind: u16, id: u16, data: &[u8]) {
        out.extend((data.len() as u32).to_le_bytes());
        out.extend(32u32.to_le_bytes());
        for value in [0xffff, kind, 0xffff, id, 0, 0, 0x1010, 0, 0, 0, 0, 0] {
            out.extend(u16::to_le_bytes(value));
        }
        out.extend(data);
        out.resize(out.len().next_multiple_of(4), 0);
    }
    const ICON: u16 = 3;
    const GROUP_ICON: u16 = 14;
    let mut out = Vec::new();
    entry(&mut out, 0, 0, &[]);
    let mut group = ico[..6].to_vec();
    let count = u16::from_le_bytes([ico[4], ico[5]]);
    for index in 0..count {
        let item = &ico[6 + 16 * index as usize..][..16];
        let field = |at: usize| u32::from_le_bytes(item[at..at + 4].try_into().unwrap()) as usize;
        entry(&mut out, ICON, index + 1, &ico[field(12)..field(12) + field(8)]);
        group.extend(&item[..12]);
        group.extend((index + 1).to_le_bytes());
    }
    entry(&mut out, GROUP_ICON, 1, &group);
    out
}
