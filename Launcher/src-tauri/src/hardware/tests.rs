use super::*;
use crate::system::Gpu;

fn planned(pc: &Pc) -> Plan {
    plan(pc, Options::default(), Default::default()).unwrap()
}

fn class_machine(name: &str, vendor: &str, gb: u64, device_id: u32, threads: usize, ram_mb: u64) -> Specs {
    Specs {
        cpu: if threads < 16 { "AMD Ryzen 5 5600" } else { "AMD Ryzen 7 5700X" }.into(),
        cores: (threads / 2).max(1),
        threads,
        avx2: true,
        avx512: false,
        avx2_half: false,
        ram_mb,
        gpu: Some(Gpu { name: name.into(), vendor: vendor.into(), vram_mb: gb * 1024, device_id, shared_mb: 0, integrated: false }),
        os: "Windows".into(),
        os_build: 26100,
        hybrid: false,
        on_battery: false,
        battery_saver: false,
        page_file: None,
        platform: Default::default(),
    }
}

fn cpu_specs(cpu: &str, cores: usize, threads: usize, avx2: bool, avx2_half: bool,
             gpu: &str, vendor: &str, vram_mb: u64, ram_mb: u64) -> Specs {
    Specs { cpu: cpu.into(), threads, cores, avx2, avx512: false, avx2_half, ram_mb,
        gpu: Some(Gpu { name: gpu.into(), vendor: vendor.into(), vram_mb, device_id: 0, shared_mb: 0, integrated: false }),
        os: "Windows 11".into(), os_build: 26100,
        hybrid: false, on_battery: false, battery_saver: false, page_file: None,
        platform: Default::default() }
}

fn machine(name: &str, gb: u64) -> Specs {
    let vendor = if name.contains("Radeon") || name.starts_with("RX") { "AMD" }
        else if name.contains("Arc") || name.contains("Intel") { "Intel" }
        else if name.starts_with("RTX") || name.contains("GTX") || name.contains("GeForce") { "NVIDIA" }
        else { "NVIDIA" };
    Specs { cpu: "AMD Ryzen 9 9950X3D".into(), threads: 32, cores: 16, avx2: true, avx512: false, avx2_half: false, ram_mb: 32700,
        gpu: Some(Gpu { name: name.into(), vendor: vendor.into(), vram_mb: gb * 1024, device_id: 0, shared_mb: 0, integrated: false }),
        os: "Windows".into(), os_build: 26100,
        hybrid: false, on_battery: false, battery_saver: false, page_file: None, platform: Default::default() }
}

fn laptop_specs(name: &str, vram_mb: u64, device_id: u32, threads: usize, ram_mb: u64) -> Specs {
    Specs { cpu: "AMD Ryzen 7 7435HS".into(), cores: 0, threads, avx2: true, avx512: false,
        avx2_half: false, ram_mb,
        gpu: Some(Gpu { name: name.into(), vendor: "NVIDIA".into(), vram_mb, device_id, shared_mb: 0, integrated: false }),
        os: "Windows 11".into(), os_build: 26100,
        hybrid: true, on_battery: false, battery_saver: false, page_file: None,
        platform: Default::default() }
}

fn four_core(name: &str, cores: usize, threads: usize, avx2: bool, avx512: bool, gpu: &str, gb: u64, ram_gb: u64) -> Specs {
    let vendor = if gpu.starts_with("RX") { "AMD" } else if gpu.starts_with("Arc") { "Intel" } else { "NVIDIA" };
    Specs {
        cpu: name.into(), cores, threads, avx2, avx512, avx2_half: false, ram_mb: ram_gb * 1024,
        gpu: Some(Gpu { name: gpu.into(), vendor: vendor.into(), vram_mb: gb * 1024, device_id: 0, shared_mb: 0, integrated: false }),
        os: "Windows".into(), os_build: 26100,
        hybrid: false, on_battery: false, battery_saver: false, page_file: None,
        platform: Default::default(),
    }
}

fn page16(name: &str, vram: u64, cpu: &str, threads: usize, page: Option<crate::system::PageFile>) -> Specs {
    let mut s = machine(name, vram);
    s.cpu = cpu.into();
    s.cores = threads / 2;
    s.threads = threads;
    s.ram_mb = 16202;
    s.avx2 = true;
    s.avx512 = false;
    s.page_file = page;
    s
}

fn managed_small() -> Option<crate::system::PageFile> {
    Some(crate::system::PageFile { configured: true, managed: true, max_mb: 0, commit_limit_mb: Some(18_000) })
}

fn gpu_pc(name: &str, vendor: &str, vram_mb: u64, device_id: u32, cpu: &str, threads: usize, ram_mb: u64) -> Specs {
    Specs { cpu: cpu.into(), threads, cores: (threads / 2).max(1), avx2: true, avx512: false, avx2_half: false, ram_mb,
        gpu: Some(Gpu { name: name.into(), vendor: vendor.into(), vram_mb, device_id, shared_mb: 0, integrated: false }),
        os: "Windows".into(), os_build: 26100,
        hybrid: false, on_battery: false, battery_saver: false, page_file: None, platform: Default::default() }
}

fn rx6700_specs(name: &str, vram_mb: u64, cpu: &str, cores: usize, threads: usize, avx2: bool, ram_mb: u64, device_id: u32) -> Specs {
    Specs { cpu: cpu.into(), threads, cores, avx2, avx512: false, avx2_half: false, ram_mb,
        gpu: Some(Gpu { name: name.into(), vendor: "AMD".into(), vram_mb, device_id, shared_mb: 0, integrated: false }),
        os: "Windows 11".into(), os_build: 26100,
        hybrid: false, on_battery: false, battery_saver: false, page_file: None, platform: Default::default() }
}

fn intel(name: &str, vram_mb: u64, cpu: &str, threads: usize, ram_mb: u64, device_id: u32, vendor: &str) -> Specs {
    let cores = if threads >= 16 { 8 } else { 3 };
    Specs { cpu: cpu.into(), threads, cores, ram_mb, avx2: true, avx512: false, avx2_half: false,
        gpu: Some(Gpu { name: name.into(), vendor: vendor.into(), vram_mb, device_id, shared_mb: 128, integrated: false }),
        os: "Windows 11".into(), os_build: 26100,
        hybrid: false, on_battery: false, battery_saver: false, page_file: None, platform: Default::default() }
}

fn arc_specs(name: &str, vram_mb: u64, device_id: u32) -> Specs {
    Specs {
        cpu: "Intel Core i5-12400F".into(),
        threads: 12,
        cores: 3,
        avx2: true,
        avx512: false,
        avx2_half: false,
        ram_mb: 16300,
        gpu: Some(Gpu { name: name.into(), vendor: "Intel".into(), vram_mb, device_id, shared_mb: 0, integrated: false }),
        os: "Windows 11".into(),
        os_build: 26100,
        hybrid: false, on_battery: false, battery_saver: false, page_file: None, platform: Default::default(),
    }
}

fn rx_machine(name: &str, device_id: u32, threads: usize, ram_mb: u64) -> Specs {
    Specs {
        cpu: "AMD Ryzen 7 5800X 8-Core Processor".into(),
        threads,
        cores: (threads / 2).max(1),
        avx2: true,
        avx512: false,
        avx2_half: false,
        ram_mb,
        gpu: Some(Gpu { name: name.into(), vendor: "AMD".into(), vram_mb: 8192, device_id, shared_mb: 0, integrated: false }),
        os: "Windows 11".into(),
        os_build: 26100,
        hybrid: false, on_battery: false, battery_saver: false, page_file: None, platform: Default::default(),
    }
}

fn amd(name: &str, gb: u64, device_id: u32, ram_gb: u32, threads: usize, avx2: bool) -> Specs {
    Specs { cpu: "AMD Ryzen 5 2600".into(), threads, cores: 3, ram_mb: u64::from(ram_gb) * 1000, avx2, avx512: false, avx2_half: false,
        gpu: Some(Gpu { name: name.into(), vendor: "AMD".into(), vram_mb: gb * 1024, device_id, shared_mb: 0, integrated: false }),
        os: "Windows".into(), os_build: 26100,
        hybrid: false, on_battery: false, battery_saver: false, page_file: None, platform: Default::default() }
}

#[test]
fn polaris_is_detected_by_name_device_id_and_vram() {
    let rx580 = detect(&amd("AMD Radeon RX 580 Series", 8, 0x67DF, 16, 8, true));
    assert_eq!((rx580.gpu.as_str(), rx580.vram, rx580.laptop, rx580.cpu.as_str(), rx580.ram),
        ("RX 580", 8, false, "older", 16));
    assert!(rx580.avx2 && !rx580.avx512);
    let rx590 = detect(&amd("Radeon RX 590 Series", 8, 0x67DF, 16, 8, true));
    assert_eq!((rx590.gpu.as_str(), rx590.vram), ("RX 590", 8));
    let gme = detect(&amd("Radeon RX 590 GME", 8, 0x67DF, 16, 8, true));
    assert_eq!((gme.gpu.as_str(), gme.vram), ("RX 590", 8));
    let generic = detect(&amd("AMD Radeon Graphics", 8, 0x67DF, 16, 8, true));
    assert_eq!((generic.gpu.as_str(), generic.vram), ("RX 580", 8));
    let sp = detect(&amd("AMD Radeon RX 580 2048SP", 8, 0x67DF, 16, 8, true));
    assert_eq!((sp.gpu.as_str(), sp.vram), ("RX 570", 8));
    let four = detect(&amd("AMD Radeon RX 580 Series", 4, 0x67DF, 16, 8, true));
    assert_eq!((four.gpu.as_str(), four.vram), ("RX 580", 4));
    let low = detect(&amd("Radeon RX 550", 4, 0x699F, 16, 8, true));
    assert_eq!((low.gpu.as_str(), low.vram, low.laptop), ("RX 550", 4, false));
    let wx = detect(&amd("Radeon Pro WX 7100", 8, 0x67C4, 16, 8, true));
    assert_eq!((wx.gpu.as_str(), wx.vram), ("RX 580", 8));
    let mobile = detect(&amd("Radeon RX 540", 4, 0x6981, 16, 8, true));
    assert_eq!((mobile.gpu.as_str(), mobile.vram, mobile.laptop), ("RX 550", 4, true));
    let laptop = detect(&amd("AMD Radeon RX 550 Laptop GPU", 4, 0x6981, 16, 8, true));
    assert_eq!((laptop.gpu.as_str(), laptop.laptop), ("RX 550", true));
    let igpu = detect(&amd("AMD Radeon(TM) Graphics", 1, 0x1638, 16, 8, true));
    assert_eq!(igpu.gpu, "Other");
    assert_eq!(detect(&machine("NVIDIA GeForce RTX 4060", 8)).gpu, "RTX 4060");
}

#[test]
fn rx_6600_class_is_detected_by_name_and_device_id() {
    let xt = detect(&rx_machine("AMD Radeon RX 6600 XT", 0x73ff, 16, 32700));
    assert_eq!((xt.gpu.as_str(), xt.vram, xt.laptop, xt.ram), ("RX 6600 XT", 8, false, 32));
    let plain = detect(&rx_machine("AMD Radeon RX 6600", 0x73ff, 16, 32700));
    assert_eq!((plain.gpu.as_str(), plain.vram, plain.laptop), ("RX 6600", 8, false));
    assert_eq!(detect(&rx_machine("AMD Radeon(TM) RX 6600 XT", 0x73ff, 16, 32700)).gpu, "RX 6600 XT");
    assert_eq!(detect(&rx_machine("Radeon RX6600", 0, 16, 32700)).gpu, "RX 6600");
    assert_eq!(detect(&rx_machine("AMD Radeon Graphics", 0x73ff, 16, 32700)).gpu, "RX 6600 XT");
    assert_eq!(detect(&rx_machine("AMD Radeon RX 7600", 0x73ff, 16, 32700)).gpu, "RX 7600");
    let mobile = detect(&rx_machine("AMD Radeon RX 6600M", 0x73ff, 16, 32700));
    assert_eq!((mobile.gpu.as_str(), mobile.laptop), ("RX 6600M", true));
    let mut low = rx_machine("AMD Radeon Graphics", 0x73ff, 16, 32700);
    low.gpu.as_mut().unwrap().vram_mb = 4096;
    assert_eq!(detect(&low).gpu, "Other");
    let mut other_vendor = rx_machine("Unknown GPU", 0x73ff, 16, 32700);
    other_vendor.gpu.as_mut().unwrap().vendor = "Intel".into();
    assert_eq!(detect(&other_vendor).gpu, "Other");
    let mut igpu = rx_machine("AMD Radeon(TM) Graphics", 0x164e, 16, 32700);
    igpu.gpu.as_mut().unwrap().vram_mb = 512;
    assert_eq!(detect(&igpu).gpu, "Other");
    let mut big = rx_machine("AMD Radeon RX 6800", 0x73bf, 16, 32700);
    big.gpu.as_mut().unwrap().vram_mb = 16384;
    assert_eq!(detect(&big).gpu, "RX 6800");
}

#[test]
fn arc_alchemist_is_detected_by_name_vendor_device_id_and_flags() {
    let a750 = detect(&arc_specs("Intel(R) Arc(TM) A750 Graphics", 8192, 0x56a1));
    assert_eq!((a750.gpu.as_str(), a750.vram, a750.laptop, a750.integrated, a750.weak_cpu),
        ("Arc A750", 8, false, false, false));
    assert_eq!((a750.cpu.as_str(), a750.ram), ("older", 16));
    let a580 = detect(&arc_specs("Intel(R) Arc(TM) A580 Graphics", 8192, 0x56a2));
    assert_eq!((a580.gpu.as_str(), a580.vram, a580.laptop), ("Arc A580", 8, false));
    let a380 = detect(&arc_specs("Intel(R) Arc(TM) A380 Graphics", 6144, 0x56a5));
    assert_eq!((a380.gpu.as_str(), a380.vram, a380.laptop), ("Arc A380", 6, false));
    let generic = detect(&arc_specs("Intel(R) Arc(TM) Graphics", 8192, 0x56a2));
    assert_eq!((generic.gpu.as_str(), generic.vram, generic.integrated), ("Arc A580", 8, false));
    assert_eq!(detect(&arc_specs("Intel(R) Arc(TM) A750E Graphics", 8192, 0x56be)).gpu, "Arc A750");
    assert_eq!(detect(&arc_specs("Intel(R) Arc(TM) A580E Graphics", 8192, 0x56bf)).gpu, "Arc A580");
    assert_eq!(detect(&arc_specs("Intel(R) Arc(TM) A380E Graphics", 6144, 0x56ba)).gpu, "Arc A380");
    assert_eq!(detect(&arc_specs("Intel(R) Arc(TM) A750 Graphics", 8192, 0x56a2)).gpu, "Arc A750");
    let mut wrong_vendor = arc_specs("Intel(R) Arc(TM) A750 Graphics", 8192, 0x56a1);
    wrong_vendor.gpu.as_mut().unwrap().vendor = "NVIDIA".into();
    wrong_vendor.gpu.as_mut().unwrap().name = "NVIDIA Graphics Device".into();
    assert_ne!(detect(&wrong_vendor).gpu, "Arc A750");
    let mobile = detect(&arc_specs("Intel(R) Arc(TM) A730M Graphics", 12288, 0x5691));
    assert_eq!((mobile.gpu.as_str(), mobile.laptop, mobile.vram), ("Arc A730M", true, 12));
    let generic_mobile = detect(&arc_specs("Intel(R) Arc(TM) Graphics", 12288, 0x5691));
    assert_eq!((generic_mobile.gpu.as_str(), generic_mobile.laptop), ("Arc A730M", true));
    let uhd = detect(&arc_specs("Intel(R) UHD Graphics 630", 128, 0));
    assert_eq!(uhd.gpu, "Other");
    assert!(uhd.integrated);
    assert!(!uhd.laptop);
    let arc_gfx = detect(&arc_specs("Intel(R) Arc(TM) Graphics", 512, 0));
    assert_eq!((arc_gfx.gpu.as_str(), arc_gfx.shared, arc_gfx.integrated), ("Arc Graphics", true, false));
    assert!(!detect(&arc_specs("Intel(R) Arc(TM) A750 Graphics", 8192, 0x56a1)).weak_cpu);
    let mut two_core = arc_specs("Intel(R) Arc(TM) A750 Graphics", 8192, 0x56a1);
    two_core.cores = 2; two_core.threads = 4;
    assert!(detect(&two_core).weak_cpu);
    let mut no_avx2 = arc_specs("Intel(R) Arc(TM) A750 Graphics", 8192, 0x56a1);
    no_avx2.avx2 = false;
    assert!(detect(&no_avx2).weak_cpu);
    let mut four_thread = arc_specs("Intel(R) Arc(TM) A750 Graphics", 8192, 0x56a1);
    four_thread.cores = 4; four_thread.threads = 4;
    assert!(!detect(&four_thread).weak_cpu);
    let old: Pc = serde_json::from_str(r#"{"laptop":false,"lowPower":false,"gpu":"Arc A750","vram":8,"cpu":"older","ram":16}"#).unwrap();
    assert!(!old.weak_cpu && !old.integrated);
}

#[test]
fn intel_igpu_class_is_detected_by_id_name_vram_cpu_and_ram() {
    let mtl = intel("Intel(R) Arc(TM) Graphics", 128, "Intel(R) Core(TM) Ultra 7 155H", 22, 16300, 0x7D55, "Intel");
    let pc = detect(&mtl);
    assert_eq!((pc.gpu.as_str(), pc.vram, pc.laptop, pc.cpu.as_str(), pc.ram, pc.weak_cpu),
        ("Arc Graphics", 8, true, "modern", 16, false));
    let lnl = intel("Intel(R) Arc(TM) 140V Graphics", 128, "Intel(R) Core(TM) Ultra 7 258V", 8, 16300, 0x64A0, "Intel");
    let pc = detect(&lnl);
    assert_eq!((pc.gpu.as_str(), pc.vram, pc.laptop, pc.cpu.as_str()), ("Arc 140V", 8, true, "older"));
    let lnl13 = intel("Intel(R) Arc(TM) 130V Graphics", 128, "Intel(R) Core(TM) Ultra 5 226V", 8, 16300, 0x6420, "Intel");
    assert_eq!(detect(&lnl13).gpu, "Arc 130V");
    let arl = intel("Intel(R) Arc(TM) Graphics", 128, "Intel(R) Core(TM) Ultra 7 265H", 16, 32694, 0x7D51, "Intel");
    let pc = detect(&arl);
    assert_eq!((pc.gpu.as_str(), pc.vram, pc.laptop), ("Arc Graphics", 8, true));
    assert_eq!(pc.ram, 32);
    let generic = intel("Intel(R) Graphics", 128, "Intel(R) Core(TM) Ultra 5 125U", 12, 16300, 0x7D40, "Intel");
    assert_eq!(detect(&generic).gpu, "Intel Graphics");
    let by_name = intel("Intel(R) Arc(TM) Graphics", 128, "Intel(R) Core(TM) Ultra 5 125H", 18, 16300, 0, "Intel");
    assert_eq!(detect(&by_name).gpu, "Arc Graphics");
    let iris = intel("Intel(R) Iris(R) Xe Graphics", 128, "Intel(R) Core(TM) i7-1165G7", 8, 16300, 0x9A49, "Intel");
    let pc = detect(&iris);
    assert_eq!((pc.gpu.as_str(), pc.vram, pc.laptop, pc.weak_cpu), ("Iris Xe", 8, true, false));
    let uhd = intel("Intel(R) UHD Graphics", 128, "Intel(R) Core(TM) i5-1235U", 12, 16300, 0x46A0, "Intel");
    assert_eq!(detect(&uhd).gpu, "UHD Graphics");
    assert_eq!(detect(&machine("Intel(R) Arc(TM) A770 Graphics", 16)).gpu, "Arc A770");
    let arc_mobile = intel("Intel(R) Arc(TM) A370M Graphics", 4096, "Intel(R) Core(TM) i7-12700H", 20, 16300, 0x5693, "Intel");
    assert_eq!((detect(&arc_mobile).gpu.as_str(), detect(&arc_mobile).laptop), ("Arc A370M", true));
    let xe_max = intel("Intel(R) Iris(R) Xe MAX Graphics", 4096, "Intel(R) Core(TM) i7-1165G7", 8, 16300, 0x4905, "Intel");
    assert_ne!(detect(&xe_max).gpu, "Iris Xe");
    let old_uhd = intel("Intel(R) UHD Graphics 620", 128, "Intel(R) Core(TM) i5-8250U", 8, 8100, 0x5917, "Intel");
    assert_eq!(detect(&old_uhd).gpu, "Other");
    let wrong = intel("Intel(R) Arc(TM) Graphics", 128, "AMD Ryzen 7 9700X", 16, 32694, 0x7D55, "Other");
    assert_ne!(detect(&wrong).gpu, "Arc Graphics");
    let weak_cpu = intel("Intel(R) Arc(TM) Graphics", 128, "Intel(R) Celeron(R) N4500", 2, 8100, 0x7D55, "Intel");
    assert!(detect(&weak_cpu).weak_cpu);
}

#[test]
fn rx6700_xt_is_detected_by_name_vendor_device_id_and_vram() {
    let spec = rx6700_specs("AMD Radeon RX 6700 XT", 12243, "AMD Ryzen 5 5600X 6-Core Processor", 6, 12, true, 16306, 0x73df);
    let pc = detect(&spec);
    assert_eq!((pc.gpu.as_str(), pc.vram, pc.laptop, pc.integrated, pc.weak_cpu),
        ("RX 6700 XT", 12, false, false, false));
    assert_eq!((pc.cpu.as_str(), pc.ram), ("six", 16));
    let generic = rx6700_specs("AMD Radeon(TM) Graphics", 12243, "AMD Ryzen 5 5600X", 6, 12, true, 16306, 0x73df);
    let pc = detect(&generic);
    assert_eq!((pc.gpu.as_str(), pc.vram, pc.laptop, pc.integrated), ("RX 6700 XT", 12, false, false));
    let mut wrong_vendor = generic.clone();
    wrong_vendor.gpu.as_mut().unwrap().vendor = "NVIDIA".into();
    wrong_vendor.gpu.as_mut().unwrap().name = "NVIDIA Graphics Device".into();
    assert_ne!(detect(&wrong_vendor).gpu, "RX 6700 XT");
    let sibling = rx6700_specs("AMD Radeon RX 6750 XT", 12243, "AMD Ryzen 5 5600X", 6, 12, true, 16306, 0x73df);
    let pc = detect(&sibling);
    assert_eq!((pc.gpu.as_str(), pc.vram, pc.laptop), ("RX 6750 XT", 12, false));
    let mobile = rx6700_specs("AMD Radeon RX 6700M", 10240, "AMD Ryzen 7 6800H", 8, 16, true, 16306, 0);
    let pc = detect(&mobile);
    assert_eq!((pc.gpu.as_str(), pc.vram, pc.laptop, pc.integrated), ("RX 6700M", 10, true, false));
    let igpu = rx6700_specs("AMD Radeon(TM) Graphics", 512, "AMD Ryzen 7 6800H", 8, 16, true, 16306, 0x164e);
    let pc = detect(&igpu);
    assert_eq!((pc.gpu.as_str(), pc.integrated, pc.laptop), ("Other", true, false));
    let ok = rx6700_specs("AMD Radeon RX 6700 XT", 12243, "AMD Ryzen 5 5600X", 6, 12, true, 16306, 0x73df);
    assert!(!detect(&ok).weak_cpu);
    let two_core = rx6700_specs("AMD Radeon RX 6700 XT", 12243, "Intel Pentium G4560", 2, 4, true, 16306, 0x73df);
    assert!(detect(&two_core).weak_cpu);
    let no_avx2 = rx6700_specs("AMD Radeon RX 6700 XT", 12243, "AMD Phenom II X6", 6, 6, false, 16306, 0x73df);
    assert!(detect(&no_avx2).weak_cpu);
    let old: Pc = serde_json::from_str(r#"{"laptop":false,"lowPower":false,"gpu":"RX 6700 XT","vram":12,"cpu":"older","ram":16}"#).unwrap();
    assert!(!old.weak_cpu && !old.integrated);
}

#[test]
fn device_ids_are_bounded_and_shared_ids_are_allowed() {
    let data = include_str!("../../hardware-presets.json");
    assert!(parse(data).is_some());
    assert!(parse(&data.replace("\"deviceIds\": [9475, 9476]", "\"deviceIds\": [0]")).is_none());
    assert!(parse(&data.replace("\"deviceIds\": [9475, 9476]", "\"deviceIds\": [65536]")).is_none());
    assert!(parse(&data.replace("\"deviceIds\": [9475, 9476]", "\"deviceIds\": [9475, 8644]")).is_some());
}

#[test]
fn added_gtx16_rows_are_recognised_without_changing_tiers() {
    for (name, expected, laptop) in [
        ("NVIDIA GeForce GTX 1650 SUPER", "GTX 1650 SUPER", false),
        ("NVIDIA GeForce GTX 1630", "GTX 1630", false),
        ("NVIDIA GeForce GTX 1650 Ti Laptop GPU", "GTX 1650 TI", true),
    ] {
        let pc = detect(&gpu_pc(name, "NVIDIA", 4096, 0, "Intel Core i5-9400F", 6, 16300));
        assert_eq!((pc.gpu.as_str(), pc.vram, pc.laptop), (expected, 4, laptop), "{name}");
        assert_eq!(planned(&pc).tier, "4 GB Cards", "{name}");
    }
    let identified = detect(&gpu_pc("NVIDIA GeForce GTX 1660 SUPER", "NVIDIA", 6144, 8644,
        "Intel Core i5-9400F", 6, 16300));
    assert_eq!((identified.gpu.as_str(), identified.vram), ("GTX 1660 SUPER", 6));
}

#[test]
fn detects_16gb_small_or_managed_pagefile_class() {
    let managed = page16("NVIDIA GeForce RTX 4060", 8, "AMD Ryzen 5 5600", 12, managed_small());
    let pc = detect(&managed);
    assert!(pc.small_page_file && pc.ram == 16 && !pc.laptop);
    let small_fixed = page16("NVIDIA GeForce RTX 4060", 8, "AMD Ryzen 5 5600", 12,
        Some(crate::system::PageFile { configured: true, managed: false, max_mb: 16 * 1024, commit_limit_mb: Some(32_000) }));
    assert!(detect(&small_fixed).small_page_file);
    let none = page16("NVIDIA GeForce RTX 4060", 8, "AMD Ryzen 5 5600", 12,
        Some(crate::system::PageFile { configured: false, managed: false, max_mb: 0, commit_limit_mb: Some(16_000) }));
    assert!(detect(&none).small_page_file);
    let good = page16("NVIDIA GeForce RTX 4060", 8, "AMD Ryzen 5 5600", 12,
        Some(crate::system::PageFile { configured: true, managed: false, max_mb: 32 * 1024, commit_limit_mb: Some(48_000) }));
    assert!(!detect(&good).small_page_file);
    assert!(!detect(&page16("NVIDIA GeForce RTX 4060", 8, "AMD Ryzen 5 5600", 12, None)).small_page_file);
    let mut big = managed.clone();
    big.ram_mb = 32700;
    assert!(!detect(&big).small_page_file);
    let mut no_avx2 = managed.clone();
    no_avx2.avx2 = false;
    assert_eq!(detect(&no_avx2).cpu, "older");
    let mut igpu = managed.clone();
    igpu.gpu.as_mut().unwrap().name = "AMD Radeon(TM) Graphics".into();
    igpu.gpu.as_mut().unwrap().integrated = true;
    assert!(detect(&igpu).integrated);
    let old: Pc = serde_json::from_str(
        r#"{"laptop":false,"lowPower":false,"gpu":"RTX 4060","vram":8,"cpu":"modern","ram":16}"#,
    ).unwrap();
    assert!(!old.small_page_file && !old.integrated && old.focus == Focus::Balanced);
}

#[test]
fn four_core_cpu_class_detection_uses_cores_and_features() {
    let intel = detect(&four_core("12th Gen Intel(R) Core(TM) i3-12100", 4, 8, true, false, "RTX 4060", 8, 16));
    assert_eq!((intel.cpu.as_str(), intel.gpu.as_str()), ("quad", "RTX 4060"));
    let amd = detect(&four_core("AMD Ryzen 3 4100 4-Core Processor", 4, 8, true, false, "RX 6600", 8, 16));
    assert_eq!((amd.cpu.as_str(), amd.gpu.as_str()), ("quad", "RX 6600"));
    let i3_10 = detect(&four_core("Intel(R) Core(TM) i3-10100F CPU @ 3.60GHz", 4, 8, true, false, "RTX 2060", 6, 16));
    assert_eq!(i3_10.cpu, "quad");
    let fallback = detect(&four_core("Intel(R) Core(TM) i5-6500 CPU @ 3.20GHz", 4, 4, true, false, "RTX 4060", 8, 16));
    assert_eq!(fallback.cpu, "quad4");
    assert_eq!(detect(&four_core("Intel Core i7-11370H", 4, 8, true, true, "RTX 4060", 8, 16)).cpu, "older");
    assert_eq!(detect(&four_core("Old 4-core", 4, 8, false, false, "RTX 4060", 8, 16)).cpu, "older");
    assert_eq!(detect(&four_core("AMD Ryzen 5 3600", 6, 12, true, false, "RTX 4060", 8, 16)).cpu, "six");
    assert_eq!(detect(&four_core("Intel Core i3-12100", 0, 8, true, false, "RTX 4060", 8, 16)).cpu, "older");
}

#[test]
fn laptop_rtx_3050_4050_4060_detect_by_pci_id_vram_and_power() {
    let generic = detect(&laptop_specs("NVIDIA Graphics Device", 5920, 0x28e1, 16, 16202));
    assert_eq!((generic.gpu.as_str(), generic.vram, generic.laptop, generic.low_power),
        ("RTX 4050", 6, true, false));
    let six = detect(&laptop_specs("NVIDIA GeForce RTX 4060", 7891, 0x28e0, 16, 16202));
    assert_eq!((six.gpu.as_str(), six.vram, six.laptop), ("RTX 4060", 8, true));
    let laptop_name = detect(&laptop_specs("NVIDIA GeForce RTX 4060 Laptop GPU", 7891, 0x28e0, 16, 16202));
    assert_eq!((laptop_name.gpu.as_str(), laptop_name.vram, laptop_name.laptop), ("RTX 4060", 8, true));
    let a6 = detect(&laptop_specs("NVIDIA GeForce RTX 3050", 5920, 0x25a2, 16, 16202));
    assert_eq!((a6.gpu.as_str(), a6.vram, a6.laptop), ("RTX 3050", 6, true));
    let a4 = detect(&laptop_specs("NVIDIA GeForce RTX 3050", 3968, 0x25a2, 16, 16202));
    assert_eq!((a4.gpu.as_str(), a4.vram, a4.laptop), ("RTX 3050", 4, true));
    let explicit = detect(&laptop_specs("NVIDIA GeForce RTX 3050 6GB Laptop GPU", 5920, 0x25ac, 16, 16202));
    assert_eq!((explicit.gpu.as_str(), explicit.vram, explicit.laptop), ("RTX 3050", 6, true));
    let mut s = laptop_specs("NVIDIA GeForce RTX 4060 Laptop GPU", 7891, 0x28e0, 16, 16202);
    s.hybrid = false;
    s.on_battery = true;
    assert!(detect(&s).low_power);
    s.on_battery = false;
    s.battery_saver = true;
    assert!(detect(&s).low_power);
    let mut desktop = machine("RTX 4060", 8);
    desktop.on_battery = true;
    assert!(!detect(&desktop).low_power);
}

#[test]
fn detection_reads_storage_classes_from_the_configured_folders() {
    let root = std::env::temp_dir().join(format!("leila-detect-storage-{}-missing", std::process::id()));
    let cfg = Config { game_dir: Some(root.join("game")), install_dir: root.join("install"), ..Default::default() };
    let pc = detect_for(&machine("RTX 4060", 8), &cfg);
    assert_eq!(pc.storage, crate::system::storage_of(&std::env::temp_dir()));
    assert_eq!(pc.cache_storage, crate::system::storage_of(&std::env::temp_dir()));
    let no_game = Config { game_dir: None, ..cfg };
    assert_eq!(detect_for(&machine("RTX 4060", 8), &no_game).storage, Storage::Unknown);
}

#[test]
fn older_six_core_cpus_are_detected_by_cores_features_and_ram() {
    let r3600 = cpu_specs("AMD Ryzen 5 3600 6-Core Processor", 6, 12, true, false,
        "NVIDIA GeForce RTX 3060", "NVIDIA", 12288, 32694);
    let pc = detect(&r3600);
    assert_eq!((pc.cpu.as_str(), pc.gpu.as_str(), pc.vram, pc.ram, pc.laptop, pc.weak_cpu, pc.integrated),
        ("six", "RTX 3060", 12, 32, false, false, false));
    let r5600 = cpu_specs("AMD Ryzen 5 5600 6-Core Processor", 6, 12, true, false,
        "NVIDIA GeForce RTX 4060", "NVIDIA", 8192, 16306);
    assert_eq!(detect(&r5600).cpu, "six");
    let i5_10400 = cpu_specs("Intel(R) Core(TM) i5-10400 CPU @ 2.90GHz", 6, 12, true, false,
        "NVIDIA GeForce RTX 3060", "NVIDIA", 12288, 16306);
    assert_eq!(detect(&i5_10400).cpu, "six");
    let r1600 = cpu_specs("AMD Ryzen 5 1600 Six-Core Processor", 6, 12, true, true,
        "NVIDIA GeForce RTX 3060", "NVIDIA", 12288, 16306);
    assert_eq!(detect(&r1600).cpu, "six_weak");
    let i5_9400 = cpu_specs("Intel(R) Core(TM) i5-9400F CPU @ 2.90GHz", 6, 6, true, false,
        "NVIDIA GeForce GTX 1650", "NVIDIA", 4096, 24400);
    assert_eq!(detect(&i5_9400).cpu, "six_weak");
    assert_eq!(detect(&cpu_specs("AMD Ryzen 7 5800X 8-Core Processor", 8, 16, true, false,
        "NVIDIA GeForce RTX 3070", "NVIDIA", 8192, 16306)).cpu, "modern");
    assert_eq!(detect(&cpu_specs("AMD Ryzen 3 3300X 4-Core Processor", 4, 8, true, false,
        "NVIDIA GeForce RTX 3060", "NVIDIA", 12288, 16306)).cpu, "quad");
    assert_eq!(detect(&cpu_specs("AMD Ryzen 7 9800X3D 8-Core Processor", 8, 16, true, false,
        "NVIDIA GeForce RTX 3060", "NVIDIA", 12288, 32694)).cpu, "x3d");
    let no_avx2 = detect(&cpu_specs("AMD Phenom II X6 1090T Processor", 6, 6, false, false,
        "AMD Radeon RX 580", "AMD", 8192, 16306));
    assert_eq!((no_avx2.cpu.as_str(), no_avx2.weak_cpu), ("older", true));
    let laptop = detect(&cpu_specs("AMD Ryzen 5 4600H with Radeon Graphics", 6, 12, true, false,
        "NVIDIA GeForce RTX 3060 Laptop GPU", "NVIDIA", 6144, 16306));
    assert_eq!((laptop.laptop, laptop.cpu.as_str(), laptop.gpu.as_str(), laptop.vram),
        (true, "six", "RTX 3060", 6));
    let igpu = detect(&cpu_specs("AMD Ryzen 5 4600G with Radeon Graphics", 6, 12, true, false,
        "AMD Radeon(TM) Graphics", "AMD", 512, 16306));
    assert_eq!((igpu.gpu.as_str(), igpu.integrated), ("Other", true));
    let p = planned(&igpu);
    assert_eq!((p.tier, p.options.resolution.as_str(), p.options.frame_gen.as_str()), ("4 GB Cards", "720", "off"));
    assert!(!detect(&cpu_specs("AMD Ryzen 5 3600", 6, 12, true, false,
        "AMD Radeon RX 580", "AMD", 8192, 16306)).integrated);
    let old: Pc = serde_json::from_str(
        r#"{"laptop":false,"lowPower":false,"gpu":"RTX 3060","vram":12,"cpu":"six","ram":32}"#).unwrap();
    assert_eq!((old.cpu.as_str(), old.focus), ("six", Focus::Balanced));
    assert!(!old.weak_cpu && !old.integrated);
}

#[test]
fn midrange_1440p_detection_rejects_wrong_ids_vendors_vram_laptops_and_igpus() {
    let mobile_id = detect(&class_machine("NVIDIA GeForce RTX 3070", "NVIDIA", 8, 0x24DC, 16, 32700));
    assert_ne!(mobile_id.gpu, "RTX 3070");
    let wrong_vendor = detect(&class_machine("NVIDIA GeForce RTX 3070", "AMD", 8, 0x2484, 16, 32700));
    assert_ne!(wrong_vendor.gpu, "RTX 3070");
    let wrong_vram = detect(&class_machine("AMD Radeon RX 6800", "AMD", 8, 0x73BF, 16, 32700));
    assert_ne!(wrong_vram.gpu, "RX 6800");
    let laptop = detect(&class_machine("NVIDIA GeForce RTX 3070 Laptop GPU", "NVIDIA", 8, 0x24DC, 16, 32700));
    assert!(laptop.laptop);
    assert_eq!(laptop.gpu, "RTX 3070");
    let igpu = detect(&class_machine("AMD Radeon(TM) Graphics", "AMD", 0, 0x164E, 16, 32700));
    assert!(!igpu.laptop);
    assert_eq!(igpu.gpu, "Other");
}

fn card(gpu: &str, vram: u32, cpu: &str, ram: u32) -> Pc {
    serde_json::from_value(serde_json::json!({ "laptop": false, "lowPower": false, "gpu": gpu, "vram": vram, "cpu": cpu, "ram": ram })).unwrap()
}

#[test]
fn an_8_gb_card_gets_quality_light_with_finer_shadows() {
    let p = planned(&card("RTX 2060 SUPER", 8, "modern", 16));
    assert_eq!(p.tier, "Quality Light");
    let o = p.options;
    assert_eq!((o.console.as_str(), o.dlss.as_str(), o.texture_detail, o.frame_gen.as_str()), ("series-s", "console", 1, "fsr"));
    assert_eq!(o.graphics.levels.len(), 8);
}

#[test]
fn every_card_gets_the_recommended_preset_and_every_focus_is_valid() {
    let c = catalog();
    for g in &c.cards {
        for cpu in &c.cpu {
            for m in &c.memory {
                let mut pc = card(&g.name, g.vram, &cpu.id, m.gb);
                pc.laptop = g.laptop;
                assert_eq!(planned(&pc).tier, crate::best::recommend(&facts(&pc)).0.name);
                for focus in [Focus::Performance, Focus::Quality] {
                    pc.focus = focus;
                    let p = planned(&pc);
                    if g.vram < presets::ROOMY_GB || m.gb < 32 {
                        assert_eq!(p.options.console, "series-s", "{} {}", g.name, g.vram);
                    }
                }
            }
        }
    }
}

#[test]
fn faster_and_sharper_go_one_step_from_the_suggestion() {
    for (gpu, vram, ram, faster, usual, sharper) in [
        ("RTX 3060", 12, 16, "Quality", "Quality", "PS5 Pro"),
        ("RTX 3080", 10, 32, "Quality", "PS5 Pro", "Ultra (Series X)"),
        ("RTX 4090", 24, 32, "PS5 Pro", "Ultra (Series X)", "Ultra (Series X)"),
        ("RTX 4090", 24, 16, "Quality", "PS5 Pro", "PS5 Pro"),
        ("RTX 2060", 6, 16, "4 GB Cards", "6 GB Cards", "6 GB Cards"),
    ] {
        let mut pc = card(gpu, vram, "modern", ram);
        assert_eq!(planned(&pc).tier, usual);
        pc.focus = Focus::Performance;
        assert_eq!(planned(&pc).tier, faster);
        pc.focus = Focus::Quality;
        assert_eq!(planned(&pc).tier, sharper);
    }
}

#[test]
fn a_better_picture_on_8_gb_stays_inside_its_memory() {
    let mut pc = card("RTX 4060", 8, "modern", 16);
    pc.focus = Focus::Quality;
    let p = planned(&pc);
    assert_eq!((p.tier, p.options.texture_detail), ("PS5 Pro", 1));
    assert!(!p.advice.iter().any(|a| a.contains("video memory")));
}

#[test]
fn the_picker_and_the_presets_agree() {
    for (name, vram) in [("NVIDIA GeForce RTX 2060", 6144), ("NVIDIA GeForce RTX 4060", 8192), ("NVIDIA GeForce RTX 5080", 16384)] {
        let s = gpu_pc(name, "NVIDIA", vram, 0, "AMD Ryzen 7 9800X3D", 8, 32700);
        assert_eq!(crate::best::recommend(&facts_of(&s)).0.id, crate::best::recommend(&facts(&detect(&s))).0.id, "{name}");
    }
}

#[test]
fn slow_drives_turn_on_their_own_switches_only() {
    let mut pc = card("RTX 4060", 8, "modern", 16);
    pc.storage = Storage::Hdd;
    pc.cache_storage = Storage::Hdd;
    let first = planned(&pc);
    assert_eq!(first.options.fixes.keys().map(String::as_str).collect::<Vec<_>>(), ["LEILA_DSTORAGE_CACHE_GB", "LEILA_INFLATE_CACHE"]);
    pc.storage = Storage::Nvme;
    pc.cache_storage = Storage::Nvme;
    assert!(plan(&pc, first.options, first.presets).unwrap().options.fixes.is_empty());
}
