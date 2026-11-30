use std::io::Write as _;

fn print_lines(lines: &[&str]) {
    for line in lines {
        println!("{line}"); // lint
    }
}

fn stdout_per_line(lines: &[&str]) {
    for line in lines {
        let _ = writeln!(std::io::stdout(), "{line}"); // lint
    }
}

fn locked_once(lines: &[&str]) {
    let mut out = std::io::stdout().lock();
    for line in lines {
        let _ = writeln!(out, "{line}");
    }
}

fn stderr_is_fine(lines: &[&str]) {
    for line in lines {
        eprintln!("{line}");
    }
}

fn main() {
    println!("one");
    print_lines(&["a"]);
    stdout_per_line(&["a"]);
    locked_once(&["a"]);
    stderr_is_fine(&["a"]);
}
