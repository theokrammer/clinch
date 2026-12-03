use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use clinch_cli::{
    handle_approve, handle_export_tests, handle_generate, handle_sync_tests, handle_test,
    handle_verify, ClinchConfig, TestOptions,
};
use clinch_core::ScenarioDocument;

fn workspace_fixture_dir(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name)
}

fn copy_fixture_to_temp(name: &str) -> tempfile::TempDir {
    let src_root = workspace_fixture_dir(name);
    assert!(
        src_root.is_dir(),
        "Expected fixture directory at {}",
        src_root.display()
    );

    let tmp = tempfile::tempdir().expect("create tempdir");
    let dst_root = tmp.path();

    for entry in walkdir::WalkDir::new(&src_root)
        .into_iter()
        .filter_map(|e| e.ok())
    {
        let rel = entry.path().strip_prefix(&src_root).unwrap();
        if rel.as_os_str().is_empty() {
            continue;
        }
        let target = dst_root.join(rel);
        if entry.file_type().is_dir() {
            fs::create_dir_all(&target).unwrap();
        } else if entry.file_type().is_file() {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::copy(entry.path(), &target).unwrap();
        }
    }

    tmp
}

#[test]
fn e2e_fixture_js_esm_full_offline_pipeline() {
    let tmp = copy_fixture_to_temp("js-esm");
    let dir = tmp.path();

    handle_sync_tests(dir).expect("sync-tests on js-esm");
    handle_generate(dir, false, false, true, true).expect("generate --record on js-esm");
    handle_approve(dir, None).expect("approve on js-esm");
    handle_verify(dir).expect("verify on js-esm");

    assert!(dir.join("tests/_clinch/js/index.js").is_file());
    let pkg = fs::read_to_string(dir.join("tests/_clinch/js/package.json")).unwrap();
    assert!(pkg.contains(r#""type": "commonjs""#));

    let bridge = fs::read_to_string(dir.join("tests/clinch.bridge.test.mjs")).unwrap();
    assert!(bridge.contains("require('./_clinch/js/index.js')"));
    assert!(!bridge.contains("require('@clinch/jest')"));

    let pricing_doc: ScenarioDocument = serde_json::from_str(
        &fs::read_to_string(dir.join("tests/scenarios/pricing.clinch.json")).unwrap(),
    )
    .unwrap();
    assert!(pricing_doc
        .targets
        .iter()
        .any(|t| t.id == "applyDiscount" && !t.scenarios.is_empty()));
    assert!(pricing_doc
        .targets
        .iter()
        .any(|t| t.id == "makeMultiplier" && !t.scenarios.is_empty()));

    let stateful_doc: ScenarioDocument = serde_json::from_str(
        &fs::read_to_string(dir.join("tests/scenarios/stateful.clinch.json")).unwrap(),
    )
    .unwrap();
    assert!(stateful_doc
        .targets
        .iter()
        .any(|t| t.id == "Counter.increment" && !t.scenarios.is_empty()));

    let out = Command::new("node")
        .args(["--test", "tests/clinch.bridge.test.mjs"])
        .current_dir(dir)
        .env_remove("CLINCH_JS_HYDRATOR")
        .output()
        .expect("run node --test on js-esm bridge");
    assert!(
        out.status.success(),
        "node --test on js-esm failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let exported = handle_export_tests(dir, Some(Path::new("tests/generated")), None, &[])
        .expect("export-tests on js-esm");
    assert!(!exported.is_empty(), "expected exported .test.mjs files");
    let mut node_args = vec!["--test".to_string()];
    for p in &exported {
        node_args.push(p.to_string_lossy().to_string());
    }
    let exported_out = Command::new("node")
        .args(&node_args)
        .current_dir(dir)
        .output()
        .expect("run node --test on generated js-esm suites");
    assert!(
        exported_out.status.success(),
        "node --test on exported suites failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&exported_out.stdout),
        String::from_utf8_lossy(&exported_out.stderr)
    );
}

#[test]
fn e2e_fixture_php_basic_full_offline_pipeline() {
    let tmp = copy_fixture_to_temp("php-basic");
    let dir = tmp.path();

    handle_sync_tests(dir).expect("sync-tests on php-basic");
    handle_generate(dir, false, false, true, true).expect("generate --record on php-basic");
    handle_approve(dir, None).expect("approve on php-basic");
    handle_verify(dir).expect("verify on php-basic");

    assert!(dir.join("tests/_clinch/php/autoload.php").is_file());
    let bridge = fs::read_to_string(dir.join("tests/ClinchBridgeTest.php")).unwrap();
    assert!(bridge.contains("require_once __DIR__ . '/_clinch/php/autoload.php';"));

    let money_doc: ScenarioDocument = serde_json::from_str(
        &fs::read_to_string(dir.join("tests/scenarios/Money.clinch.json")).unwrap(),
    )
    .unwrap();
    assert!(money_doc
        .targets
        .iter()
        .any(|t| t.id.ends_with("Money::of") && !t.scenarios.is_empty()));
    assert!(money_doc
        .targets
        .iter()
        .any(|t| t.id.ends_with("Money::add") && !t.scenarios.is_empty()));

    let abs_doc: ScenarioDocument = serde_json::from_str(
        &fs::read_to_string(dir.join("tests/scenarios/AbstractFormatter.clinch.json")).unwrap(),
    )
    .unwrap();
    let wrap_target = abs_doc
        .targets
        .iter()
        .find(|t| t.id.ends_with("AbstractFormatter::wrap"))
        .expect("AbstractFormatter::wrap target");
    assert!(
        wrap_target
            .scenarios
            .iter()
            .any(|s| s.concrete_class.is_some()),
        "AbstractFormatter::wrap should synthesize a concrete_class scenario"
    );

    let php_driver = r#"
require 'src/Money.php';
require 'src/AbstractFormatter.php';
require 'src/BracketFormatter.php';
require 'tests/_clinch/php/autoload.php';

$hydrator = new \Clinch\Hydrator\ClinchHydrator();
$tc = new class {
    public int $assertions = 0;
    public function assertEquals($e, $a): void {
        $this->assertions++;
        if ($e != $a) { throw new \RuntimeException("assertEquals failed"); }
    }
    public function assertSame($e, $a): void {
        $this->assertions++;
        if ($e !== $a) { throw new \RuntimeException("assertSame failed"); }
    }
    public function assertTrue($v): void {
        $this->assertions++;
        if ($v !== true) { throw new \RuntimeException("assertTrue failed"); }
    }
    public function assertFalse($v): void {
        $this->assertions++;
        if ($v !== false) { throw new \RuntimeException("assertFalse failed"); }
    }
    public function assertNull($v): void {
        $this->assertions++;
        if ($v !== null) { throw new \RuntimeException("assertNull failed"); }
    }
    public function expectException(string $class): void {}
};

$files = glob('tests/scenarios/*.clinch.json');
sort($files);
foreach ($files as $file) {
    $doc = json_decode(file_get_contents($file), true, 512, JSON_THROW_ON_ERROR);
    foreach ($doc['targets'] as $target) {
        foreach ($target['scenarios'] as $scenario) {
            if (!empty($scenario['skip_reason']) || ($scenario['status'] ?? null) === 'skip') {
                continue;
            }
            $scenario['$target_id'] = $target['id'];
            $hydrator->executeScenario($file, $scenario, $tc);
        }
    }
}
if ($tc->assertions === 0) {
    fwrite(STDERR, "No assertions executed\n");
    exit(2);
}
echo "PHP_OK:" . $tc->assertions . "\n";
"#;

    let out = Command::new("php")
        .args(["-r", php_driver])
        .current_dir(dir)
        .output()
        .expect("run php offline replay");
    assert!(
        out.status.success(),
        "php offline replay failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let php_exported = handle_export_tests(dir, Some(Path::new("tests/generated")), None, &[])
        .expect("export-tests on php-basic");
    assert!(!php_exported.is_empty(), "expected exported PHPUnit test files");
    let mut combined_php = String::new();
    for p in &php_exported {
        let lint = Command::new("php")
            .args(["-l", &p.to_string_lossy()])
            .current_dir(dir)
            .output()
            .expect("php -l generated suite");
        assert!(
            lint.status.success(),
            "php -l failed for {}:\n{}",
            p.display(),
            String::from_utf8_lossy(&lint.stderr)
        );
        combined_php.push_str(&fs::read_to_string(p).unwrap());
    }
    assert!(combined_php.contains("public function test_"));
    assert!(combined_php.contains("Money::of("));
    assert!(combined_php.contains("BracketFormatter"));
    assert!(combined_php.contains("$this->assert"));
}

#[test]
fn e2e_fixture_ts_advanced_generation_and_rpc() {
    let tmp = copy_fixture_to_temp("ts-advanced");
    let dir = tmp.path();

    handle_sync_tests(dir).expect("sync-tests on ts-advanced");
    handle_generate(dir, false, false, false, true).expect("generate on ts-advanced");
    handle_verify(dir).expect("verify on ts-advanced");

    let bridge = fs::read_to_string(dir.join("tests/clinch.bridge.test.ts")).unwrap();
    assert!(bridge.contains("from './_clinch/js/index.js'"));
    assert!(!bridge.contains("from '@clinch/jest'"));

    let doc: ScenarioDocument = serde_json::from_str(
        &fs::read_to_string(dir.join("tests/scenarios/workflow.clinch.json")).unwrap(),
    )
    .unwrap();
    let publish = doc
        .targets
        .iter()
        .find(|t| t.id == "OrderWorkflow.publish")
        .expect("OrderWorkflow.publish target");
    assert!(!publish.scenarios.is_empty());

    // Switch extractor to rpc:ts-extractor and verify regeneration succeeds
    let mut cfg = ClinchConfig::load_from_dir(dir).unwrap();
    cfg.languages.get_mut("typescript").unwrap().extractor = "rpc:ts-extractor".to_string();
    cfg.save_to_dir(dir).unwrap();

    handle_generate(dir, true, false, false, true).expect("rpc:ts-extractor generate");
    let rpc_doc: ScenarioDocument = serde_json::from_str(
        &fs::read_to_string(dir.join("tests/scenarios/workflow.clinch.json")).unwrap(),
    )
    .unwrap();
    assert!(rpc_doc.source.analyzer.starts_with("rpc:"));
    assert!(rpc_doc
        .targets
        .iter()
        .any(|t| t.id == "BasePolicy.allows" && !t.scenarios.is_empty()));
    assert!(rpc_doc
        .targets
        .iter()
        .any(|t| t.id == "StrictPolicy.threshold" && !t.scenarios.is_empty()));

    let vitest_files = handle_export_tests(dir, Some(Path::new("tests/generated")), None, &[])
        .expect("export-tests vitest on ts-advanced");
    assert!(!vitest_files.is_empty());
    let vitest_src = fs::read_to_string(&vitest_files[0]).unwrap();
    assert!(vitest_src.contains("describe("));
    assert!(vitest_src.contains("it("));
    assert!(vitest_src.contains("vi.fn()") || vitest_src.contains("expect("));

    let jest_files = handle_export_tests(
        dir,
        Some(Path::new("tests/generated-jest")),
        Some("jest"),
        &[],
    )
    .expect("export-tests jest on ts-advanced");
    assert!(!jest_files.is_empty());
    let jest_src = fs::read_to_string(&jest_files[0]).unwrap();
    assert!(jest_src.contains("describe("));
    assert!(jest_src.contains("it("));
    assert!(jest_src.contains("jest.fn()") || jest_src.contains("expect("));
}

#[test]
fn e2e_fixture_js_esm_clinch_test_command() {
    let tmp = copy_fixture_to_temp("js-esm");
    let dir = tmp.path();

    handle_sync_tests(dir).expect("sync-tests on js-esm");
    handle_generate(dir, false, false, true, true).expect("generate --record on js-esm");
    handle_approve(dir, None).expect("approve on js-esm");

    let pkg_before = fs::read_to_string(dir.join("package.json")).unwrap();

    // 1. Bridge mode with coverage enabled (default)
    handle_test(dir, &TestOptions::default()).expect("handle_test bridge with coverage");

    // 2. Bridge mode with --no-coverage
    handle_test(
        dir,
        &TestOptions {
            coverage: false,
            ..TestOptions::default()
        },
    )
    .expect("handle_test bridge without coverage");

    // 3. Exported native suites with coverage enabled
    handle_export_tests(dir, Some(Path::new("tests/generated")), None, &[])
        .expect("export-tests on js-esm");
    handle_test(
        dir,
        &TestOptions {
            native: true,
            coverage: true,
            ..TestOptions::default()
        },
    )
    .expect("handle_test native with coverage");

    assert_eq!(
        fs::read_to_string(dir.join("package.json")).unwrap(),
        pkg_before,
        "clinch test must not modify project config files"
    );
}
