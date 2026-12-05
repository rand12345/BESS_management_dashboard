use std::collections::BTreeSet;

const OPENAPI: &str = include_str!("../../docs/api/openapi.yaml");
const METHODS: &[&str] = &[
    "get", "post", "put", "delete", "patch", "options", "head", "trace",
];

#[test]
fn openapi_operations_match_router_registrations() {
    let mut routes = BTreeSet::new();
    // Axum 0.7 has no public router introspection. Read the literal .route calls
    // where the top-level router and its two merged routers are built.
    for source in [
        include_str!("../src/adapters/ws_api.rs"),
        include_str!("../src/adapters/rest_api.rs"),
        include_str!("../src/adapters/admin.rs"),
    ] {
        // Route assembly precedes the test modules, which can register their
        // own mock HTTP endpoints.
        let production = source
            .split_once("\n#[cfg(test)]")
            .map_or(source, |(code, _)| code);
        for call in production.split(".route(").skip(1) {
            let call = call
                .trim_start()
                .strip_prefix('"')
                .expect("a literal route path");
            let (path, rest) = call.split_once('"').unwrap();
            let path = path
                .split('/')
                .map(|part| {
                    part.strip_prefix(':')
                        .map_or_else(|| part.to_owned(), |param| format!("{{{param}}}"))
                })
                .collect::<Vec<_>>()
                .join("/");
            let binding = rest.trim_start().strip_prefix(',').unwrap().trim_start();
            let method = binding.split_once('(').unwrap().0;
            assert!(
                METHODS.contains(&method),
                "unrecognized method binding for {path}"
            );
            assert!(routes.insert((path.clone(), method.to_owned())));

            // Count parentheses until the .route call closes, then look for
            // chained MethodRouter bindings only within that call.
            let mut depth = 1;
            let end = binding
                .find(|ch| {
                    match ch {
                        '(' => depth += 1,
                        ')' => depth -= 1,
                        _ => {}
                    }
                    depth == 0
                })
                .expect("balanced route call");
            for method in METHODS {
                if binding[..end].contains(&format!(".{method}(")) {
                    assert!(routes.insert((path.clone(), (*method).to_owned())));
                }
            }
        }
    }

    // The spec keeps paths at two spaces and Path Item operations at four.
    let paths = OPENAPI.split_once("\npaths:\n").unwrap().1;
    let paths = paths.split_once("\ncomponents:\n").unwrap().0;
    let mut openapi = BTreeSet::new();
    let mut path = None;
    for line in paths.lines() {
        if let Some(item) = line
            .strip_prefix("  /")
            .and_then(|line| line.strip_suffix(':'))
        {
            path = Some(format!("/{item}"));
        }
        if let Some(method) = line
            .strip_prefix("    ")
            .and_then(|line| line.strip_suffix(':'))
        {
            if METHODS.contains(&method) {
                assert!(openapi.insert((path.clone().unwrap(), method.to_owned())));
            }
        }
    }
    assert_eq!(
        (
            routes.difference(&openapi).collect::<Vec<_>>(),
            openapi.difference(&routes).collect::<Vec<_>>()
        ),
        (vec![], vec![]),
        "undocumented operations followed by documented but unregistered operations"
    );
}
