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
        "hunter.json"
    } else {
        let expected = std::fs::read_to_string(root.join("expected")).unwrap();
        let id = if expected.starts_with("#3 Fixture issue\n") {
            "issue"
        } else {
            "h0"
        };
        assert!(prompt.contains(&format!("id=\"{id}\">\n{expected}\n</untrusted-")));
        if prompt.starts_with("Repository croquete1/r.\n\n") {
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
