use sigmaos_dpkg_gencontrol::*;
use std::fs;
use std::path::Path;

fn fixture(dir: &Path) {
    fs::create_dir_all(dir.join("debian/tmp")).unwrap();
    fs::write(
        dir.join("debian/control"),
        "Source: probe\nSection: misc\nPriority: optional\nMaintainer: A U Thor <a@b>\n\n\
         Package: probe\nArchitecture: any\nDepends: ${misc:Depends}, b (>= 1.0) [amd64], c | d (<= 3)\n\
         Provides: pv1 (= 1.0), pv2\nXB-Custom: cust\nDescription: test pkg\n long\n",
    )
    .unwrap();
    fs::write(
        dir.join("debian/changelog"),
        "probe (1.0-1) unstable; urgency=medium\n\n  * init\n\n -- A <a@b>  Mon, 01 Jan 2024 00:00:00 +0000\n",
    )
    .unwrap();
    fs::write(dir.join("debian/substvars"), "misc:Depends=zz\n").unwrap();
}

fn opts_for(dir: &Path) -> GenOptions {
    let mut o = GenOptions::new();
    o.control_file = dir.join("debian/control");
    o.changelog_file = dir.join("debian/changelog");
    o.build_dir = dir.join("debian/tmp");
    o.host_arch = Some("amd64".into());
    // debian/substvars is CWD-relative in the real tool; tests use the
    // -T equivalent pointing at the fixture copy.
    let sv = dir.join("debian/substvars");
    if sv.exists() {
        o.substvar_files.push(sv);
    }
    o
}

#[test]
fn arrange_fixture_act_generate_assert_control_output() {
    let dir = std::env::temp_dir().join(format!("gc-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fixture(&dir);

    let res = generate(&opts_for(&dir)).unwrap();

    assert!(res.control_text.contains("Package: probe\n"));
    assert!(res.control_text.contains("Version: 1.0-1\n"));
    assert!(res.control_text.contains("Architecture: amd64\n"));
    assert!(res
        .control_text
        .contains("Depends: zz, b (>= 1.0), c | d (<= 3)\n"));
    assert!(res.control_text.contains("Provides: pv1 (= 1.0), pv2\n"));
    assert!(res.control_text.contains("Custom: cust\n"));
    // Canonical order: Package < Version < Architecture < ... < Section
    let pkg_pos = res.control_text.find("Package:").unwrap();
    let ver_pos = res.control_text.find("Version:").unwrap();
    let arch_pos = res.control_text.find("Architecture:").unwrap();
    let sec_pos = res.control_text.find("Section:").unwrap();
    assert!(pkg_pos < ver_pos && ver_pos < arch_pos && arch_pos < sec_pos);
    assert_eq!(res.filename, "probe_1.0-1_amd64.deb");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn arrange_multi_pkg_act_generate_assert_package_selection() {
    let dir = std::env::temp_dir().join(format!("gc-test2-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("debian/tmp")).unwrap();
    fs::write(
        dir.join("debian/control"),
        "Source: probe\nSection: misc\nPriority: optional\nMaintainer: A <a@b>\n\n\
         Package: probe\nArchitecture: amd64\nDescription: one\n d\n\n\
         Package: probe-tools\nArchitecture: all\nDescription: two\n d\n",
    )
    .unwrap();
    fs::write(
        dir.join("debian/changelog"),
        "probe (1.0-1) unstable; urgency=medium\n\n  * x\n\n -- A <a@b>  Mon, 01 Jan 2024 00:00:00 +0000\n",
    )
    .unwrap();

    // No -p with multiple packages must fail.
    let err = generate(&opts_for(&dir)).unwrap_err();
    assert!(err.message.contains("must specify package"));

    let mut o = opts_for(&dir);
    o.package = Some("probe-tools".into());
    let res = generate(&o).unwrap();
    assert!(res.control_text.contains("Architecture: all\n"));
    assert_eq!(res.filename, "probe-tools_1.0-1_all.deb");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn arrange_bad_dep_act_generate_assert_error_25_semantics() {
    let dir = std::env::temp_dir().join(format!("gc-test3-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("debian/tmp")).unwrap();
    fs::write(
        dir.join("debian/control"),
        "Source: probe\nSection: misc\nPriority: optional\nMaintainer: A <a@b>\n\n\
         Package: probe\nArchitecture: any\nDepends: bad dep here\nDescription: t\n d\n",
    )
    .unwrap();
    fs::write(
        dir.join("debian/changelog"),
        "probe (1.0-1) unstable; urgency=medium\n\n  * x\n\n -- A <a@b>  Mon, 01 Jan 2024 00:00:00 +0000\n",
    )
    .unwrap();

    let err = generate(&opts_for(&dir)).unwrap_err();
    assert!(err
        .message
        .contains("parsing package 'probe' Depends field"));
    assert!(err
        .warnings
        .iter()
        .any(|w| w.contains("can't parse dependency")));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn arrange_substvars_act_generate_assert_expansion_and_warnings() {
    let dir = std::env::temp_dir().join(format!("gc-test4-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("debian/tmp")).unwrap();
    fs::write(
        dir.join("debian/control"),
        "Source: probe\nSection: misc\nPriority: optional\nMaintainer: A <a@b>\n\n\
         Package: probe\nArchitecture: any\nDepends: ${misc:Depends} ${undef:Var}\n\
         Description: t\n d\n",
    )
    .unwrap();
    fs::write(
        dir.join("debian/changelog"),
        "probe (1.0-1) unstable; urgency=medium\n\n  * x\n\n -- A <a@b>  Mon, 01 Jan 2024 00:00:00 +0000\n",
    )
    .unwrap();
    fs::write(
        dir.join("debian/substvars"),
        "misc:Depends=real\nunused:Var=x\n",
    )
    .unwrap();

    let res = generate(&opts_for(&dir)).unwrap();
    assert!(res.control_text.contains("Depends: real\n"));
    // undefined var expands empty with warning
    assert!(res
        .warnings
        .iter()
        .any(|w| w.contains("${undef:Var} used, but is not defined")));
    // defined-but-unused warns
    assert!(res
        .warnings
        .iter()
        .any(|w| w.contains("${unused:Var} unused, but is defined")));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn arrange_installed_size_act_generate_assert_ki_b_blocks() {
    let dir = std::env::temp_dir().join(format!("gc-test5-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("debian/tmp/sub")).unwrap();
    fs::write(dir.join("debian/tmp/sub/f"), vec![0u8; 5000]).unwrap();
    fs::write(
        dir.join("debian/control"),
        "Source: probe\nSection: misc\nPriority: optional\nMaintainer: A <a@b>\n\n\
         Package: probe\nArchitecture: any\nDescription: t\n d\n",
    )
    .unwrap();
    fs::write(
        dir.join("debian/changelog"),
        "probe (1.0-1) unstable; urgency=medium\n\n  * x\n\n -- A <a@b>  Mon, 01 Jan 2024 00:00:00 +0000\n",
    )
    .unwrap();

    let res = generate(&opts_for(&dir)).unwrap();
    // tmp(+1) + sub(+1) + file ceil(5000/1024)=5 → 7
    assert!(res.control_text.contains("Installed-Size: 7\n"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn arrange_udeb_act_generate_assert_type_stripping() {
    let dir = std::env::temp_dir().join(format!("gc-test6-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("debian/tmp")).unwrap();
    fs::write(
        dir.join("debian/control"),
        "Source: probe\nSection: debian-installer\nPriority: optional\nMaintainer: A <a@b>\n\n\
         Package: probe-udeb\nArchitecture: amd64\nPackage-Type: udeb\n\
         Homepage: https://example.com\nDescription: udeb\n d\n",
    )
    .unwrap();
    fs::write(
        dir.join("debian/changelog"),
        "probe (1.0-1) unstable; urgency=medium\n\n  * x\n\n -- A <a@b>  Mon, 01 Jan 2024 00:00:00 +0000\n",
    )
    .unwrap();

    let res = generate(&opts_for(&dir)).unwrap();
    assert!(!res.control_text.contains("Package-Type"));
    assert!(!res.control_text.contains("Homepage"));
    assert_eq!(res.filename, "probe-udeb_1.0-1_amd64.udeb");

    let _ = fs::remove_dir_all(&dir);
}
