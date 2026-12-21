fn literal_words(command: &str) -> bool {
    command.bytes().all(|b| {
        b.is_ascii_alphanumeric() || b" ._-/".contains(&b) || cfg!(windows) && b":\\".contains(&b)
    })
}

#[cfg(windows)]
pub(crate) fn cmd(command: &str) -> bool {
    if !literal_words(command) {
        return false;
    }
    let command = command.trim().to_ascii_lowercase();
    let (name, args) = command.split_once(' ').unwrap_or((&command, ""));
    match name {
        "ver" | "cd" | "chdir" => args.is_empty(),
        "dir" | "echo" => true,
        "type" => !args.is_empty(),
        _ => false,
    }
}

#[cfg(windows)]
pub(crate) fn powershell(script: &str) -> bool {
    if !script.is_ascii() || script.contains(['\r', '\n']) {
        return false;
    }
    let script = script.trim().to_ascii_lowercase();
    script
        .strip_suffix(';')
        .unwrap_or(&script)
        .split(';')
        .all(|part| powershell_query(part.trim()))
}

#[cfg(windows)]
fn powershell_query(part: &str) -> bool {
    const MAX_SHARED_SLEEP_SECONDS: u8 = 60;
    match part {
        "get-location"
        | "get-date"
        | "get-host"
        | "$psversiontable"
        | "$psversiontable.psversion"
        | "[environment]::osversion.versionstring"
        | "[environment]::processorcount"
        | "([security.principal.windowsprincipal][security.principal.windowsidentity]::getcurrent()).isinrole([security.principal.windowsbuiltinrole]::administrator)"
        | "get-psdrive -psprovider filesystem"
        | "get-psdrive c | select-object used,free"
        | "get-psdrive c | select-object used,free | format-list"
        | "get-childitem"
        | "get-childitem -name"
        | "get-childitem -force" => return true,
        _ => {}
    }
    if let Some(seconds) = part.strip_prefix("start-sleep -seconds ") {
        return seconds.bytes().all(|b| b.is_ascii_digit())
            && seconds
                .parse::<u8>()
                .is_ok_and(|n| n <= MAX_SHARED_SLEEP_SECONDS);
    }
    let Some((name, args)) = part.split_once(' ') else {
        return false;
    };
    let args = args.trim_start();
    let path = match name {
        "write-output" => return literal_words(args) && !args.starts_with('-'),
        "get-childitem" => args.strip_suffix(" -name").unwrap_or(args),
        "get-content" | "get-item" | "test-path" => args,
        _ => return false,
    };
    let path = path.strip_prefix("-literalpath ").unwrap_or(path);
    let (path, quoted) = match path.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
        Some(quoted) => (quoted, true),
        None if !path.contains(' ') && !path.starts_with('-') => (path, false),
        None => return false,
    };
    let relative = match path.as_bytes() {
        [drive, b':', b'\\' | b'/', ..] if drive.is_ascii_alphabetic() => &path[3..],
        _ => path,
    };
    !path.is_empty()
        && !relative.contains(':')
        && if quoted {
            relative.split(['(', ')']).all(literal_words)
        } else {
            literal_words(relative)
        }
}

#[cfg(unix)]
pub(crate) fn unix(args: &serde_json::Value) -> bool {
    if let Some(program) = args["program"].as_str() {
        return system_query(program);
    }
    let Some(command) = args["command"].as_str().filter(|c| literal_words(c)) else {
        return false;
    };
    let command = command.trim();
    let name = command.split(' ').next().unwrap_or_default();
    matches!(name, "pwd" | "echo") || system_query(name)
}

#[cfg(unix)]
fn system_query(program: &str) -> bool {
    let Some(name) = program
        .strip_prefix("/bin/")
        .or_else(|| program.strip_prefix("/usr/bin/"))
    else {
        return false;
    };
    matches!(
        name,
        "cat" | "ls" | "pwd" | "uname" | "whoami" | "id" | "wc" | "head" | "tail" | "df"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn only_complete_diagnostic_commands_share_access() {
        assert!(powershell(
            r"Get-ChildItem 'C:\Program Files (x86)\Windows Kits\10\bin' -Name; Get-Location"
        ));
        assert!(powershell("Start-Sleep -Seconds 60"));
        assert!(!powershell("Start-Sleep -Seconds 61"));
        assert!(!powershell("Get-Location; winget --version"));
        assert!(!powershell("Get-Content (whoami)"));
        assert!(!powershell("Get-Item 'x'; Remove-Item 'y'"));
        for query in ["ver", "DIR /b", "type src\\main.rs"] {
            assert!(cmd(query));
        }
        for script in [
            "dir > out",
            "echo %PATH%",
            "ver & del x",
            "dir\nwhoami",
            "powershell -Command dir",
        ] {
            assert!(!cmd(script));
        }
        assert!(powershell(
            "Get-Location; Get-PSDrive C | Select-Object Used,Free | Format-List"
        ));
        for script in [
            "Get-Date; Set-Content x y",
            "Get-Item $(whoami)",
            "Get-Content foo > bar",
            "Get-ChildItem | Remove-Item",
            "Get-Item -Path",
            "Get-Location\nexit",
        ] {
            assert!(!powershell(script));
        }
    }

    #[cfg(unix)]
    #[test]
    fn shell_syntax_and_path_lookup_stay_exclusive() {
        use serde_json::json;
        assert!(unix(&json!({"command":"/bin/ls -la"})));
        assert!(unix(&json!({"program":"/usr/bin/uname","args":["-a"]})));
        for command in [
            "ls",
            "pwd; touch x",
            "echo $(id)",
            "/bin/cat x > y",
            "pwd\nrm x",
        ] {
            assert!(!unix(&json!({"command":command})));
        }
    }
}
