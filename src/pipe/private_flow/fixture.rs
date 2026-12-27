//! Offline process for private-flow acceptance. Compiled into a protected test
//! directory only. Never invoke a provider, copy prompts or print credentials.
use std::io::{Read, Write};

fn main() {
    let executable = std::env::current_exe().unwrap();
    let root = executable.parent().unwrap();
    // Observe every invocation, even one that fails before reading stdin.
    std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(root.join("calls"))
        .unwrap()
        .write_all(b"x")
        .unwrap();
    let mut prompt = String::new();
    std::io::stdin().read_to_string(&mut prompt).unwrap();
    let args: Vec<_> = std::env::args().collect();
    assert!(args.windows(2).any(|p| p == ["--model", "sonnet"]));
    assert!(args.iter().any(|a| a == "--strict-mcp-config"));
    assert!(std::env::var_os("CLAUDE_CODE_OAUTH_TOKEN").is_none());
    let file = if args.iter().any(|a| a == "--mcp-config") {
        assert!(prompt.starts_with("Repository: croquete1/r."));
        if prompt.starts_with(
            "Repository: croquete1/r. Bug report sent to us directly from GitHub Actions ",
        ) {
            let expected = std::fs::read_to_string(root.join("expected")).unwrap();
            let report = expected.strip_prefix("from: GitHub Actions\n").unwrap();
            assert!(prompt.contains("Vet note: fresh\n"));
            assert!(prompt.contains(&format!("id=\"issue\">\n{report}\n</untrusted-")));
            "repro.json"
        } else {
            "hunter.json"
        }
    } else if prompt.contains("id=\"bug\">") {
        let expected = std::fs::read_to_string(root.join("expected")).unwrap();
        let finding = std::fs::read_to_string(root.join("finding")).unwrap();
        assert!(prompt.contains(&format!("id=\"bug\">\n{expected}\n</untrusted-")));
        assert!(prompt.contains(&format!("{finding}\n</untrusted-")));
        "twin.json"
    } else {
        let expected = std::fs::read_to_string(root.join("expected")).unwrap();
        let report = expected.starts_with("from: GitHub Actions\n");
        let vet = if report {
            prompt.starts_with("Repository croquete1/r. The wrapped report was submitted directly.")
        } else {
            prompt.starts_with("Repository croquete1/r.\n\n")
        };
        let id = if expected.starts_with("#3 Fixture issue\n") || (report && vet) {
            "issue"
        } else if report {
            "r"
        } else {
            "h0"
        };
        assert!(prompt.contains(&format!("id=\"{id}\">\n{expected}\n</untrusted-")));
        if vet {
            assert_eq!(id, "issue");
            "vet.json"
        } else {
            assert!(prompt.contains(&format!(
                "Use exactly these ids as JSON keys, in this order: {id}"
            )));
            "guard.json"
        }
    };
    println!("{}", std::fs::read_to_string(root.join(file)).unwrap());
}
