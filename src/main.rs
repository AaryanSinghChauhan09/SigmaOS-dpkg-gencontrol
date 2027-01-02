#![forbid(unsafe_code)]

//! dpkg-gencontrol CLI — SigmaOS implementation.

use sigmaos_dpkg_gencontrol::{generate, update_files_list, GenOptions};
use std::path::PathBuf;
use std::process::ExitCode;

const USAGE: &str = "Usage: dpkg-gencontrol [<option>…]\n\
         \n\
         Options:\n\
         \x20 -p<package>              print control file for package\n\
         \x20 -c<control-file>         get control info from this file\n\
         \x20 -l<changelog-file>       get per-version info from this file\n\
         \x20 -v<force-version>        set version of binary package\n\
         \x20 -P<package-build-dir>    temporary build directory\n\
         \x20 -n<filename>             assume the package filename will be <filename>\n\
         \x20 -O[<file>]               write to stdout (or <file>)\n\
         \x20 -D<field>=<value>        override or add a field and value\n\
         \x20 -U<field>                remove a field\n\
         \x20 -V<name>=<value>         set a substitution variable (mark used)\n\
         \x20 -T<substvars-file>       read variables here, not debian/substvars\n\
         \x20 -?, --help               show this help message\n\
         \x20     --version            show the version";

fn usage() -> ! {
    eprintln!("{USAGE}");
    std::process::exit(2);
}

fn help() -> ! {
    println!("{USAGE}");
    std::process::exit(0);
}

fn main() -> ExitCode {
    let mut opts = GenOptions::new();
    let mut stdout_mode = false;
    let mut stdout_file: Option<PathBuf> = None;
    let mut files_list = PathBuf::from("debian/files");
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if a == "--help" || a == "-?" {
            help();
        } else if a == "--version" {
            println!("dpkg-gencontrol (SigmaOS) 1.22");
            return ExitCode::SUCCESS;
        } else if let Some(v) = a.strip_prefix("-p") {
            opts.package = Some(v.to_string());
        } else if let Some(v) = a.strip_prefix("-c") {
            opts.control_file = PathBuf::from(v);
        } else if let Some(v) = a.strip_prefix("-l") {
            opts.changelog_file = PathBuf::from(v);
        } else if let Some(v) = a.strip_prefix("-F") {
            // changelog format — accepted, ignored (native parser)
            let _ = v;
        } else if let Some(v) = a.strip_prefix("-v") {
            opts.force_version = Some(v.to_string());
        } else if let Some(v) = a.strip_prefix("-f") {
            files_list = PathBuf::from(v);
        } else if let Some(v) = a.strip_prefix("-P") {
            opts.build_dir = PathBuf::from(v);
        } else if let Some(v) = a.strip_prefix("-n") {
            opts.force_filename = Some(v.to_string());
        } else if a == "-O" {
            stdout_mode = true;
        } else if let Some(v) = a.strip_prefix("-O") {
            stdout_mode = true;
            stdout_file = Some(PathBuf::from(v));
        } else if let Some(v) = a.strip_prefix("-D") {
            match v.split_once('=') {
                Some((k, val)) => opts.overrides.push((k.to_string(), val.to_string())),
                None => {
                    eprintln!("dpkg-gencontrol: -D needs field=value");
                    return ExitCode::from(2);
                }
            }
        } else if let Some(v) = a.strip_prefix("-U") {
            opts.removes.push(v.to_string());
        } else if let Some(v) = a.strip_prefix("-V") {
            match v.split_once('=') {
                Some((k, val)) => opts.substvar_marks.push((k.to_string(), val.to_string())),
                None => {
                    eprintln!("dpkg-gencontrol: -V needs name=value");
                    return ExitCode::from(2);
                }
            }
        } else if let Some(v) = a.strip_prefix("-T") {
            opts.substvar_files.push(PathBuf::from(v));
        } else if a == "-is" || a == "-ip" || a == "-isp" || a == "-ips" {
            // deprecated, ignored
        } else {
            eprintln!("dpkg-gencontrol: unknown option {a}");
            usage();
        }
        i += 1;
    }

    match generate(&opts) {
        Ok(res) => {
            for w in &res.warnings {
                eprintln!("dpkg-gencontrol: warning: {w}");
            }
            if stdout_mode {
                if let Some(f) = stdout_file {
                    if let Err(e) = std::fs::write(&f, &res.control_text) {
                        eprintln!("dpkg-gencontrol: cannot write {}: {e}", f.display());
                        return ExitCode::FAILURE;
                    }
                } else {
                    print!("{}", res.control_text);
                }
            } else {
                // Write DEBIAN/control + update debian/files.
                let out_path = opts.build_dir.join("DEBIAN/control");
                // Real tool writes <file>.new then renames; it does NOT
                // create the DEBIAN directory.
                let tmp_path = out_path.with_extension("control.new");
                let tmp_path = tmp_path.with_file_name("control.new");
                if let Err(e) = std::fs::write(&tmp_path, &res.control_text) {
                    eprintln!(
                        "dpkg-gencontrol: error: cannot write {}: {e}",
                        tmp_path.display()
                    );
                    return ExitCode::FAILURE;
                }
                if let Err(e) = std::fs::rename(&tmp_path, &out_path) {
                    eprintln!(
                        "dpkg-gencontrol: error: cannot install output control file '{}': {e}",
                        out_path.display()
                    );
                    return ExitCode::FAILURE;
                }
                let pkg = res
                    .control_text
                    .lines()
                    .find_map(|l| l.strip_prefix("Package: ").map(|s| s.to_string()))
                    .unwrap_or_default();
                let arch = res
                    .control_text
                    .lines()
                    .find_map(|l| l.strip_prefix("Architecture: ").map(|s| s.to_string()))
                    .unwrap_or_default();
                if let Err(e) = update_files_list(&files_list, &res, &pkg, &arch) {
                    eprintln!(
                        "dpkg-gencontrol: cannot update {}: {e}",
                        files_list.display()
                    );
                    return ExitCode::FAILURE;
                }
            }
            ExitCode::SUCCESS
        }
        Err(f) => {
            for w in &f.warnings {
                eprintln!("dpkg-gencontrol: warning: {w}");
            }
            eprintln!("dpkg-gencontrol: error: {}", f.message);
            ExitCode::from(25)
        }
    }
}
