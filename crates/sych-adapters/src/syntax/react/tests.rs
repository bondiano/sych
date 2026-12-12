use super::*;

fn kinds(source: &str) -> Vec<(SyntaxKind, u32)> {
    facts(source, "a.tsx", &[])
        .expect("parses")
        .into_iter()
        .map(|r| (r.kind, r.start))
        .collect()
}

#[test]
fn imports_are_found_with_their_source() {
    let found = facts(
        "import { a } from \"./a\";\nimport type {\n  B,\n} from \"./b\";\n",
        "x.ts",
        &[],
    )
    .expect("parses");
    let imports: Vec<_> = found
        .iter()
        .filter(|r| r.kind == SyntaxKind::Import)
        .map(|r| (r.start, r.end, r.detail.as_str()))
        .collect();
    assert_eq!(imports, [(1, 1, "./a"), (2, 4, "./b")]);
}

#[test]
fn effect_cleanup_and_unpaired_resources() {
    let leaky = "function A() {\n  useEffect(() => {\n    window.addEventListener('resize', f);\n    setInterval(tick, 1000);\n  }, []);\n  return null;\n}\n";
    let found = kinds(leaky);
    for k in [
        SyntaxKind::EffectWithoutCleanup,
        SyntaxKind::UnpairedListener,
        SyntaxKind::UnpairedTimer,
    ] {
        assert!(found.contains(&(k, 2)), "{k:?} in {found:?}");
    }
    let clean = "function A() {\n  React.useEffect(() => {\n    window.addEventListener('resize', f);\n    return () => window.removeEventListener('resize', f);\n  }, []);\n}\n";
    let found = kinds(clean);
    assert!(
        found.contains(&(SyntaxKind::EffectWithCleanup, 2)),
        "{found:?}"
    );
    assert!(
        !found
            .iter()
            .any(|(k, _)| *k == SyntaxKind::UnpairedListener)
    );
}

#[test]
fn stale_async_response_versus_guarded_fetch() {
    let stale = "function A({ id }) {\n  useEffect(() => {\n    fetch(`/o/${id}`).then(r => r.json()).then(setOrder);\n  }, [id]);\n}\n";
    assert!(kinds(stale).contains(&(SyntaxKind::AsyncEffectUnguarded, 2)));
    let guarded = "function A({ id }) {\n  useEffect(() => {\n    let ignore = false;\n    fetch(`/o/${id}`).then(r => r.json()).then(o => { if (!ignore) setOrder(o); });\n    return () => { ignore = true; };\n  }, [id]);\n}\n";
    let found = kinds(guarded);
    assert!(
        found.contains(&(SyntaxKind::AsyncEffectGuarded, 2)),
        "{found:?}"
    );
    assert!(found.contains(&(SyntaxKind::EffectWithCleanup, 2)));
}

#[test]
fn inputs_forms_mutations_and_custom_hooks() {
    let source = "export const Form = () => {\n  const [isSaving, setIsSaving] = useState(false);\n  const save = useMutation({ onSuccess: () => client.invalidateQueries(['o']) });\n  const user = useCurrentUser();\n  return (<form onSubmit={submit}>\n    <input value={name} />\n    <input defaultValue=\"x\" />\n  </form>);\n};\n";
    let found = facts(source, "a.tsx", &[]).expect("parses");
    let has = |k: SyntaxKind, line: u32| found.iter().any(|r| r.kind == k && r.start == line);
    assert!(
        !has(SyntaxKind::AsyncStateFlag, 2),
        "isSaving is not a listed flag name"
    );
    assert!(has(SyntaxKind::MutationCall, 3) && has(SyntaxKind::InvalidationCall, 3));
    assert!(has(SyntaxKind::CustomHookCall, 4));
    assert!(has(SyntaxKind::FormSubmit, 5));
    assert!(has(SyntaxKind::ControlledInput, 6) && has(SyntaxKind::ControlledWithoutHandler, 6));
    assert!(has(SyntaxKind::UncontrolledInput, 7));
    assert!(found.iter().all(|r| r.symbol.as_deref() == Some("Form")));
    let skipped = facts(
        "it.skip('saves', () => {});\ndescribe.only('x', () => {});\n",
        "a.test.ts",
        &[],
    )
    .expect("parses");
    assert_eq!(
        skipped
            .iter()
            .filter(|r| r.kind == SyntaxKind::TestSkipped)
            .count(),
        2
    );
    let flags = facts(
        "function A() { const [isLoading, setIsLoading] = useState(false); }",
        "a.ts",
        &[],
    )
    .expect("parses");
    assert!(flags.iter().any(|r| r.kind == SyntaxKind::AsyncStateFlag));
}

#[test]
fn ts_catch_swallow_fallback_rethrow_and_promise_catch_are_classified() {
    let source = r"export class OrderService {
  async load(id: string) {
    try {
      return await fetchOrder(id);
    } catch (err) {
      console.warn(err);
      return null;
    }
  }

  async list(id: string) {
    try {
      return await fetchList(id);
    } catch (err) {
      return [];
    }
  }

  rethrow(id: string) {
    try {
      return syncLoad(id);
    } catch (err) {
      throw err;
    }
  }

  wrapped(id: string) {
    try {
      return syncLoad(id);
    } catch (err) {
      throw new AppError(err);
    }
  }

  promiseSwallow(p: Promise<number>) {
    return p.catch(() => 0);
  }

  promiseRethrow(p: Promise<number>) {
    return p.catch((e) => Promise.reject(e));
  }
}
";
    let found = facts(source, "orders.ts", &[]).expect("parses");
    let by_kind = |k: SyntaxKind| -> Vec<(u32, Option<&str>)> {
        found
            .iter()
            .filter(|r| r.kind == k)
            .map(|r| (r.start, r.symbol.as_deref()))
            .collect()
    };
    assert_eq!(
        by_kind(SyntaxKind::SwallowedException),
        [(5, Some("OrderService.load"))]
    );
    assert_eq!(
        by_kind(SyntaxKind::ErrorFallback),
        [
            (14, Some("OrderService.list")),
            (36, Some("OrderService.promiseSwallow")),
        ]
    );
    assert_eq!(
        by_kind(SyntaxKind::NoOpRethrow),
        [(22, Some("OrderService.rethrow"))]
    );
    assert!(
        !found
            .iter()
            .any(|r| r.symbol.as_deref() == Some("OrderService.wrapped")),
        "wrapped throw propagates"
    );
    assert!(
        !found
            .iter()
            .any(|r| r.symbol.as_deref() == Some("OrderService.promiseRethrow")),
        "Promise.reject propagates"
    );
}
