//! The recursive walk behind the `type_hierarchy` RPC, and the check for
//! whether a class is a `Protocol`.
//!
//! [`TypeWalker`] gets each class's direct neighbours from a function passed to
//! it, so the walk can be tested on an in-memory graph without a `ty`.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;

use anyhow::Result;

use crate::daemon::protocol::{TypeNode, MAX_TYPE_DEPTH};
use crate::daemon::server::{node_key, NodeKey};
use crate::lsp::protocol::{TypeDirection, TypeHierarchyItem};

/// How a class was expanded when the walk last reached it.
#[derive(Clone, Copy)]
struct Expansion {
    /// Levels that were left below the class.
    budget: u32,
    /// Whether the depth limit removed anything from the subtree. `false`
    /// while the class is still being expanded.
    cut: bool,
}

/// Depth-first walker over the type hierarchy.
///
/// Each class is expanded once per tree and marked `deduped` when it is met
/// again, which also ends the walk on a cycle. The exception is a class whose
/// subtree was cut by the depth limit: when it is met again with more levels
/// left, it is expanded again, because pointing at the cut subtree would hide
/// classes that are within the limit.
///
/// Accepted limit: in an inheritance cycle, a class that points back at one
/// still being expanded counts as complete, so with more than 20 levels some
/// classes within the limit can be left out. ty breaks cycles in `.py` files
/// but reports them in `.pyi` files. Treating a class in progress as cut would
/// instead expand classes twice in ordinary small cycles, all for a hierarchy
/// that Python itself rejects.
pub struct TypeWalker<F> {
    /// Fetches the direct neighbours of a class in `direction`.
    fetch: F,
    direction: TypeDirection,
    /// `file://` prefix of the workspace root, with a trailing slash.
    workspace_uri_prefix: String,
    /// The classes expanded so far in the current tree.
    expanded: HashMap<NodeKey, Expansion>,
}

impl<F, Fut> TypeWalker<F>
where
    F: Fn(TypeHierarchyItem) -> Fut + Send,
    Fut: Future<Output = Result<Vec<TypeHierarchyItem>>> + Send,
{
    pub fn new(fetch: F, direction: TypeDirection, workspace_uri_prefix: String) -> Self {
        Self { fetch, direction, workspace_uri_prefix, expanded: HashMap::new() }
    }

    /// Walk the whole tree below `item`.
    ///
    /// The root is the class the user asked for, so it is located and expanded
    /// even when it is external.
    pub async fn walk_root(&mut self, item: &TypeHierarchyItem) -> Result<TypeNode> {
        // Each tree has to be readable on its own, so `deduped` must never
        // point into another one.
        self.expanded.clear();
        let mut root = self.node(item);
        self.expand(item, &mut root, 0).await?;
        Ok(root)
    }

    /// Build a node for `item`, without children.
    fn node(&self, item: &TypeHierarchyItem) -> TypeNode {
        TypeNode {
            name: item.name.clone(),
            kind: item.kind.clone(),
            detail: item.detail.clone(),
            uri: Some(item.uri.clone()),
            line: Some(item.selection_range.start.line),
            column: Some(item.selection_range.start.character),
            external: is_external(&item.uri, &self.workspace_uri_prefix),
            deduped: false,
            truncated: false,
            children: Vec::new(),
        }
    }

    /// Fill in the children of `node`, the node built for `item` at `level`.
    ///
    /// Returns whether the depth limit cut anything from the subtree. Boxed
    /// because this is an async function that calls itself.
    fn expand<'s>(
        &'s mut self,
        item: &'s TypeHierarchyItem,
        node: &'s mut TypeNode,
        level: u32,
    ) -> Pin<Box<dyn Future<Output = Result<bool>> + Send + 's>> {
        Box::pin(async move {
            let key = node_key(item);
            let budget = MAX_TYPE_DEPTH - level;
            self.expanded.insert(key.clone(), Expansion { budget, cut: false });

            // Fetched at the limit too: that is the only way to tell a class
            // that was cut from one that has no neighbours.
            let mut neighbours = (self.fetch)(item.clone()).await?;
            let mut cut = false;

            if budget == 0 {
                cut = !neighbours.is_empty();
                node.truncated = cut;
                neighbours.clear();
            }
            // Supertypes stay as ty returns them, in declaration order.
            if self.direction == TypeDirection::Subtypes {
                neighbours.sort_by_cached_key(node_key);
            }

            for neighbour in &neighbours {
                let mut child = self.node(neighbour);
                if child.external {
                    (child.uri, child.line, child.column) = (None, None, None);
                } else {
                    match self.expanded.get(&node_key(neighbour)) {
                        Some(earlier) if !earlier.cut || earlier.budget >= budget - 1 => {
                            child.deduped = true;
                            cut |= earlier.cut;
                        }
                        _ => cut |= self.expand(neighbour, &mut child, level + 1).await?,
                    }
                }
                node.children.push(child);
            }

            self.expanded.insert(key, Expansion { budget, cut });
            Ok(cut)
        })
    }
}

/// Whether a class is not the project's own code: outside the workspace, or in
/// a `site-packages` directory inside it (an in-project `.venv`).
///
/// ty percent-encodes its URIs and the prefix is not encoded, so the URI is
/// decoded first. Otherwise a space in the workspace path would make every
/// class external and the tree silently incomplete. The rest of tyf does not
/// decode yet: <https://github.com/mojzis/ty-find/issues/190>.
fn is_external(uri: &str, workspace_uri_prefix: &str) -> bool {
    percent_decode(uri)
        .strip_prefix(workspace_uri_prefix)
        .is_none_or(|relative| relative.split('/').any(|segment| segment == "site-packages"))
}

/// Replace each `%XX` with the byte it stands for. Anything else stays as it is.
pub(super) fn percent_decode(text: &str) -> String {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let Some((&first, tail)) = rest.split_first() {
        let escaped = (first == b'%')
            .then(|| tail.get(..2))
            .flatten()
            .filter(|hex| hex.iter().all(u8::is_ascii_hexdigit))
            .and_then(|hex| std::str::from_utf8(hex).ok())
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        bytes.push(escaped.unwrap_or(first));
        rest = if escaped.is_some() { &tail[2..] } else { tail };
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Whether the class whose name starts at `line`/`column` (0-based) in `source`
/// is itself a `Protocol`, i.e. lists `Protocol` among its own bases.
///
/// `ty` does not report this: the supertypes of a protocol class are just
/// `object`. Inheriting from a protocol class does not make a class one.
///
/// The check goes by the name `Protocol`, so a class of that name from another
/// library also counts. That only adds a note; the tree is not affected.
pub fn is_protocol_class(source: &str, line: u32, column: u32) -> bool {
    let bases = class_bases(source, line, column);
    if bases.is_empty() {
        return false;
    }
    let imports = ProtocolImports::from_source(source);
    bases.iter().any(|base| match base.rsplit_once('.') {
        Some((module, name)) => name == "Protocol" && !is_asyncio(module),
        None => {
            imports.typing.contains(base) || (base == "Protocol" && !imports.asyncio.contains(base))
        }
    })
}

/// `asyncio.Protocol` is an ordinary base class, not a typing construct.
fn is_asyncio(module: &str) -> bool {
    module == "asyncio" || module.starts_with("asyncio.")
}

/// The positional bases in a class header, without whitespace, comments and
/// subscripts: `(Generic[T], t.Protocol[T], metaclass=M)` gives `Generic` and
/// `t.Protocol`.
fn class_bases(source: &str, line: u32, column: u32) -> Vec<String> {
    let mut rest = source.split_inclusive('\n').skip(line as usize);
    let Some(first) = rest.next().and_then(|text| text.get(column as usize..)) else {
        return Vec::new();
    };

    let mut bases = Vec::new();
    let mut base = String::new();
    let mut open: Vec<char> = Vec::new();
    // Set inside the parentheses that hold the bases, unlike those of a type
    // parameter bound, which sit inside square brackets.
    let mut in_bases = false;
    let mut chars = first.chars().chain(rest.flat_map(str::chars));

    while let Some(c) = chars.next() {
        match c {
            '#' => {
                chars.by_ref().find(|&c| c == '\n');
            }
            '"' | '\'' => {
                while let Some(quoted) = chars.next() {
                    if quoted == '\\' {
                        chars.next();
                    } else if quoted == c {
                        break;
                    }
                }
            }
            '(' | '[' | '{' => {
                in_bases |= c == '(' && open.is_empty();
                open.push(c);
            }
            ')' | ']' | '}' => {
                open.pop();
                if open.is_empty() && in_bases {
                    break;
                }
            }
            // The end of a header without bases.
            ':' if open.is_empty() => break,
            ',' if in_bases && open.len() == 1 => bases.push(std::mem::take(&mut base)),
            _ if in_bases && open.len() == 1 && !c.is_whitespace() && c != '\\' => base.push(c),
            _ => {}
        }
    }
    bases.push(base);
    bases.retain(|base| !base.is_empty() && !base.contains('='));
    bases
}

/// The names a file gives to `Protocol` through `from ... import`.
#[derive(Default)]
struct ProtocolImports {
    /// Names for `typing.Protocol`, from `typing` or any module that re-exports it.
    typing: HashSet<String>,
    /// Names for the unrelated `asyncio.Protocol`.
    asyncio: HashSet<String>,
}

impl ProtocolImports {
    fn from_source(source: &str) -> Self {
        let mut imports = Self::default();
        let mut lines = source.lines().map(|line| line.split('#').next().unwrap_or_default());

        while let Some(line) = lines.next() {
            let Some((module, names)) =
                line.trim_start().strip_prefix("from ").and_then(|rest| rest.split_once(" import"))
            else {
                continue;
            };
            let mut names = names.to_string();
            while (names.contains('(') && !names.contains(')')) || names.ends_with('\\') {
                let Some(next) = lines.next() else { break };
                names.push(' ');
                names.push_str(next);
            }
            let found =
                if is_asyncio(module.trim()) { &mut imports.asyncio } else { &mut imports.typing };
            for name in names.replace(['(', ')', '\\'], " ").split(',') {
                let mut words = name.split_whitespace();
                match (words.next(), words.next(), words.next()) {
                    (Some("Protocol"), None, None) => found.insert("Protocol".to_string()),
                    (Some("Protocol"), Some("as"), Some(alias)) => found.insert(alias.to_string()),
                    _ => false,
                };
            }
        }
        imports
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lsp::protocol::{Position, Range, SymbolKind};
    use std::sync::Mutex;

    const PREFIX: &str = "file:///w/";

    /// An item at `uri:line`. The name also names the class in the graph.
    fn item_at(name: &str, uri: &str, line: u32) -> TypeHierarchyItem {
        let start = Position { line, character: 6 };
        let range = Range { start: start.clone(), end: start };
        TypeHierarchyItem {
            name: name.to_string(),
            kind: SymbolKind::Class,
            detail: Some("m".to_string()),
            uri: uri.to_string(),
            range: range.clone(),
            selection_range: range,
            tags: None,
            extra: serde_json::Map::new(),
        }
    }

    /// An in-memory hierarchy: every class and, per class, its neighbours in
    /// the order ty would return them.
    #[derive(Default)]
    struct Graph {
        items: HashMap<String, TypeHierarchyItem>,
        edges: HashMap<String, Vec<String>>,
        fetched: Mutex<Vec<String>>,
        fails_on: Option<String>,
    }

    impl Graph {
        /// Each `(class, neighbours)` pair; classes get lines in first-mention order.
        fn new(edges: &[(&str, &[&str])]) -> Self {
            let mut graph = Self::default();
            for (from, to) in edges {
                for name in std::iter::once(from).chain(to.iter()) {
                    let line = u32::try_from(graph.items.len()).unwrap();
                    graph
                        .items
                        .entry((*name).to_string())
                        .or_insert_with(|| item_at(name, "file:///w/m.py", line));
                }
                graph
                    .edges
                    .insert((*from).to_string(), to.iter().map(ToString::to_string).collect());
            }
            graph
        }

        /// `K0 <- K1 <- ... <- K{last}`.
        fn chain(last: usize) -> Self {
            let names: Vec<String> = (0..=last).map(|i| format!("K{i}")).collect();
            let next: Vec<[&str; 1]> = names.iter().skip(1).map(|n| [n.as_str()]).collect();
            let edges: Vec<(&str, &[&str])> =
                names.iter().zip(&next).map(|(n, next)| (n.as_str(), &next[..])).collect();
            Self::new(&edges)
        }

        fn place(mut self, name: &str, uri: &str, line: u32) -> Self {
            self.items.insert(name.to_string(), item_at(name, uri, line));
            self
        }

        fn neighbours(&self, name: &str) -> Result<Vec<TypeHierarchyItem>> {
            self.fetched.lock().unwrap().push(name.to_string());
            if self.fails_on.as_deref() == Some(name) {
                anyhow::bail!("ty failed on {name}");
            }
            let names = self.edges.get(name).cloned().unwrap_or_default();
            Ok(names.iter().map(|n| self.items[n].clone()).collect())
        }

        async fn walk_all(&self, roots: &[&str], direction: TypeDirection) -> Result<Vec<String>> {
            let fetch = |item: TypeHierarchyItem| async move { self.neighbours(&item.name) };
            let mut walker = TypeWalker::new(fetch, direction, PREFIX.to_string());
            let mut trees = Vec::new();
            for root in roots {
                trees.push(render(&walker.walk_root(&self.items[*root]).await?));
            }
            Ok(trees)
        }

        async fn subtypes(&self, root: &str) -> String {
            self.walk_all(&[root], TypeDirection::Subtypes).await.unwrap().remove(0)
        }
    }

    /// `A(B C^)`: children in parentheses, `^` deduped, `!` cut, `~` external.
    fn render(node: &TypeNode) -> String {
        let mut out = node.name.clone();
        for (set, marker) in [(node.deduped, '^'), (node.truncated, '!'), (node.external, '~')] {
            if set {
                out.push(marker);
            }
        }
        if !node.children.is_empty() {
            let children: Vec<String> = node.children.iter().map(render).collect();
            out = format!("{out}({})", children.join(" "));
        }
        out
    }

    #[tokio::test]
    async fn nests_indirect_neighbours_and_keeps_positions() {
        let graph = Graph::new(&[("A", &["B"]), ("B", &["C"])]);
        assert_eq!(graph.subtypes("A").await, "A(B(C))");

        let fetch = |item: TypeHierarchyItem| {
            let neighbours = graph.neighbours(&item.name);
            async move { neighbours }
        };
        let mut walker = TypeWalker::new(fetch, TypeDirection::Subtypes, PREFIX.to_string());
        let root = walker.walk_root(&graph.items["A"]).await.unwrap();
        let child = &root.children[0];
        assert_eq!(child.uri.as_deref(), Some("file:///w/m.py"));
        assert_eq!((child.line, child.column), (Some(1), Some(6)));
        assert_eq!(child.detail.as_deref(), Some("m"));
    }

    #[tokio::test]
    async fn diamond_is_expanded_once() {
        let graph = Graph::new(&[("A", &["B", "C"]), ("B", &["D"]), ("C", &["D"]), ("D", &["E"])]);
        assert_eq!(graph.subtypes("A").await, "A(B(D(E)) C(D^))");
        assert_eq!(graph.fetched.lock().unwrap().iter().filter(|n| *n == "D").count(), 1);
    }

    /// `class X(Mid, Top)`: the second visit has more levels left than the
    /// first, which on its own is no reason to print the subtree again.
    #[tokio::test]
    async fn complete_subtree_is_not_repeated_at_a_shallower_level() {
        let graph = Graph::new(&[("Top", &["Mid", "X"]), ("Mid", &["X"]), ("X", &["Y"])]);
        assert_eq!(graph.subtypes("Top").await, "Top(Mid(X(Y)) X^)");
    }

    /// `K20` is cut below the chain, then met directly under the root.
    #[tokio::test]
    async fn cut_subtree_is_expanded_again_with_more_levels_left() {
        let mut graph = Graph::chain(22);
        graph.edges.get_mut("K0").unwrap().push("K20".to_string());
        let tree = graph.subtypes("K0").await;
        assert!(tree.contains("K19(K20!)"), "{tree}");
        assert!(tree.ends_with(" K20(K21(K22)))"), "{tree}");
    }

    /// `P` is complete except that its child `K20` was already cut, so it
    /// counts as cut itself.
    #[tokio::test]
    async fn pointing_at_a_cut_subtree_counts_as_cut() {
        let mut graph = Graph::chain(21);
        graph = graph.place("P", "file:///w/m.py", 90);
        graph.edges.get_mut("K18").unwrap().push("P".to_string());
        graph.edges.insert("P".to_string(), vec!["K20".to_string()]);
        graph.edges.get_mut("K0").unwrap().push("P".to_string());
        let tree = graph.subtypes("K0").await;
        assert!(tree.contains("K18(K19(K20!) P(K20^))"), "{tree}");
        assert!(tree.ends_with(" P(K20(K21)))"), "{tree}");
    }

    #[tokio::test]
    async fn cycle_terminates() {
        let graph = Graph::new(&[("A", &["B"]), ("B", &["A", "B"])]);
        assert_eq!(graph.subtypes("A").await, "A(B(A^ B^))");
    }

    #[tokio::test]
    async fn twenty_levels_are_complete_and_twenty_one_are_cut() {
        let complete = Graph::chain(20).subtypes("K0").await;
        assert!(complete.contains("K20)"), "{complete}");
        assert!(!complete.contains('!'), "{complete}");

        let cut = Graph::chain(21).subtypes("K0").await;
        assert!(cut.contains("K20!)"), "{cut}");
        assert!(!cut.contains("K21"), "{cut}");
    }

    #[tokio::test]
    async fn external_class_has_no_location_and_is_not_expanded() {
        let graph = Graph::new(&[("A", &["Lib"]), ("Lib", &["Base"])]).place(
            "Lib",
            "file:///w/.venv/lib/site-packages/lib.py",
            3,
        );
        let fetch = |item: TypeHierarchyItem| {
            let neighbours = graph.neighbours(&item.name);
            async move { neighbours }
        };
        let mut walker = TypeWalker::new(fetch, TypeDirection::Supertypes, PREFIX.to_string());
        let root = walker.walk_root(&graph.items["A"]).await.unwrap();
        assert_eq!(render(&root), "A(Lib~)");
        let lib = &root.children[0];
        assert_eq!((&lib.uri, lib.line, lib.column), (&None, None, None));
        assert_eq!(*graph.fetched.lock().unwrap(), ["A"]);

        // Asked for by name, the same class is a normal root.
        let root = walker.walk_root(&graph.items["Lib"]).await.unwrap();
        assert_eq!(render(&root), "Lib~(Base)");
        assert_eq!(root.line, Some(3));
    }

    #[tokio::test]
    async fn subtypes_are_sorted_and_supertypes_keep_their_order() {
        let graph = Graph::new(&[("A", &["Z", "Y", "X"])])
            .place("X", "file:///w/a.py", 9)
            .place("Y", "file:///w/b.py", 10)
            .place("Z", "file:///w/b.py", 9);
        assert_eq!(graph.subtypes("A").await, "A(X Z Y)");
        let up = graph.walk_all(&["A"], TypeDirection::Supertypes).await.unwrap();
        assert_eq!(up, ["A(Z Y X)"]);
    }

    #[tokio::test]
    async fn trees_do_not_share_expanded_classes() {
        let graph = Graph::new(&[("A", &["B"]), ("B", &["C"])]);
        let trees = graph.walk_all(&["A", "B", "A"], TypeDirection::Subtypes).await.unwrap();
        assert_eq!(trees, ["A(B(C))", "B(C)", "A(B(C))"]);
    }

    #[tokio::test]
    async fn a_failed_fetch_fails_the_walk() {
        let mut graph = Graph::new(&[("A", &["B", "C"])]);
        graph.fails_on = Some("C".to_string());
        let error = graph.walk_all(&["A"], TypeDirection::Subtypes).await.unwrap_err();
        assert_eq!(error.to_string(), "ty failed on C");
    }

    #[test]
    fn external_means_outside_the_workspace_or_in_site_packages() {
        for (uri, external) in [
            ("file:///w/pkg/a.py", false),
            ("file:///w/my-site-packages/a.py", false),
            ("file:///elsewhere/a.py", true),
            ("file:///w/.venv/lib/python3.12/site-packages/lib/a.py", true),
            ("file:///w2/a.py", true),
        ] {
            assert_eq!(is_external(uri, PREFIX), external, "{uri}");
        }
        // Only directories below the workspace root count.
        assert!(!is_external("file:///x/site-packages/p/a.py", "file:///x/site-packages/p/"));
    }

    #[test]
    fn external_check_decodes_the_uris_ty_returns() {
        let prefix = "file:///w/sp ace/\u{e9}/";
        assert!(!is_external("file:///w/sp%20ace/%C3%A9/a.py", prefix));
        assert!(!is_external("file:///w/sp ace/\u{e9}/a.py", prefix));
        assert!(is_external("file:///w/other%20dir/a.py", prefix));
        assert_eq!(percent_decode("100%/%zz%4"), "100%/%zz%4");
    }

    /// Check the first class in `source`.
    fn is_protocol(source: &str) -> bool {
        let (line, text) =
            source.lines().enumerate().find(|(_, l)| l.trim_start().starts_with("class ")).unwrap();
        let column = text.find("class ").unwrap() + "class ".len();
        is_protocol_class(source, u32::try_from(line).unwrap(), u32::try_from(column).unwrap())
    }

    #[test]
    fn recognises_protocol_classes() {
        for source in [
            "class A(Protocol): ...",
            "class A(typing.Protocol): ...",
            "class A(Protocol[T]): ...",
            "class A(Sized, t.Protocol[K, V]): ...",
            "class A[T](Protocol): ...",
            "class A[T: (int, str)](Protocol): ...",
            "from typing import Protocol as P\nclass A(P): ...",
            "from typing import (\n    Any,  # (x\n    Protocol as P,\n)\nclass A(P[int]): ...",
            "if True:\n    class A(\n        Sized,  # not (this, one)\n        Protocol,\n    ): ...",
            "class A(Generic[\"T)\"], Protocol): ...",
            "from typing_extensions import Protocol\nclass A(Protocol): ...",
            // Typing wins when a file imports both.
            "from asyncio import Protocol\nfrom typing import Protocol\nclass A(Protocol): ...",
            "from typing import Protocol\nfrom asyncio import Protocol\nclass A(Protocol): ...",
        ] {
            assert!(is_protocol(source), "{source}");
        }
    }

    #[test]
    fn rejects_classes_that_are_not_protocols() {
        for source in [
            "class A: ...",
            "class A(): ...",
            "class A:\n    x = f(Protocol)",
            "class A(ProtocolBase): ...",
            "class A(MyProtocol, x.ProtocolBase): ...",
            "class A(Base, metaclass=Protocol): ...",
            "class A(Generic[Protocol]): ...",
            "class A[T: (Protocol, int)](Base): ...",
            "class A(Base):  # (Protocol)\n    ...",
            "class A(P): ...",
            "class A(asyncio.Protocol): ...",
            "class A(asyncio.protocols.Protocol): ...",
            "from asyncio import Protocol\nclass A(Protocol): ...",
            "from asyncio import Protocol as P\nclass A(P): ...",
            "class A(Base): ...\nclass B(Protocol): ...",
        ] {
            assert!(!is_protocol(source), "{source}");
        }
        assert!(!is_protocol_class("class A(Protocol): ...", 7, 6), "position past the end");
    }
}
