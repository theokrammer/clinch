pub struct EntrypointScaffolder;

fn php_project_root_expr(bridge_depth: usize) -> String {
    match bridge_depth {
        0 => "__DIR__".to_string(),
        1 => "dirname(__DIR__)".to_string(),
        n => format!("dirname(__DIR__, {})", n),
    }
}

fn js_project_root_expr(bridge_depth: usize) -> String {
    if bridge_depth == 0 {
        "__dirname".to_string()
    } else {
        let ups = vec![".."; bridge_depth].join("/");
        format!("path.resolve(__dirname, '{}')", ups)
    }
}

fn js_scenario_dir_expr(bridge_depth: usize, scenario_dir: &str) -> String {
    let clean = scenario_dir.trim_start_matches('/');
    if bridge_depth == 0 {
        format!("path.resolve(__dirname, '{}')", clean)
    } else {
        let ups = vec![".."; bridge_depth].join("/");
        if clean.is_empty() {
            format!("path.resolve(__dirname, '{}')", ups)
        } else {
            format!("path.resolve(__dirname, '{}/{}')", ups, clean)
        }
    }
}

impl EntrypointScaffolder {
    /// Generates PHPUnit test bridge with #[DataProvider]
    /// Supports targeted execution via CLINCH_FILE and optional CLINCH_INDEX env vars.
    pub fn generate_phpunit_bridge(scenario_dir: &str) -> String {
        Self::generate_phpunit_bridge_with_depth(scenario_dir, 1)
    }

    pub fn generate_phpunit_bridge_with_depth(scenario_dir: &str, bridge_depth: usize) -> String {
        let root_expr = php_project_root_expr(bridge_depth);
        format!(
            r#"<?php
declare(strict_types=1);

namespace Tests;

use PHPUnit\Framework\TestCase;
use PHPUnit\Framework\Attributes\DataProvider;
use Clinch\Hydrator\ClinchHydrator;

final class ClinchBridgeTest extends TestCase
{{
    #[DataProvider('scenarioProvider')]
    public function testScenario(string $file, array $scenario): void
    {{
        $hydrator = new ClinchHydrator();
        $hydrator->executeScenario($file, $scenario, $this);
    }}

    public static function scenarioProvider(): iterable
    {{
        $envFile = getenv('CLINCH_FILE');
        $fileFilter = ($envFile !== false && $envFile !== '') ? $envFile : null;

        $envFiles = getenv('CLINCH_FILES');
        $filesManifest = ($envFiles !== false && $envFiles !== '') ? $envFiles : null;

        $envIndex = getenv('CLINCH_INDEX');
        $indexFilter = ($envIndex !== false && $envIndex !== '' && is_numeric($envIndex)) ? (int)$envIndex : null;

        $envIso = getenv('CLINCH_ISOLATION_MODE');
        $isoMode = ($envIso !== false && $envIso !== '') ? strtolower((string)$envIso) : 'all';

        return self::collectScenarios($fileFilter, $indexFilter, $filesManifest, $isoMode);
    }}

    /**
     * Collect scenarios from all files or a single targeted file (+ optional 0-based index).
     */
    public static function collectScenarios(?string $filePath = null, ?int $index = null, ?string $filesManifest = null, string $isoMode = 'all'): array
    {{
        $projectRoot = {root_expr};
        $dir = $projectRoot . '/{scenario_dir}';
        $files = [];

        if ($filesManifest !== null && is_file($filesManifest)) {{
            $lines = file($filesManifest, FILE_IGNORE_NEW_LINES | FILE_SKIP_EMPTY_LINES) ?: [];
            $seen = [];
            foreach ($lines as $rawLine) {{
                $line = trim($rawLine);
                if ($line === '') {{
                    continue;
                }}
                $candidates = [$line, $projectRoot . '/' . ltrim($line, '/'), $dir . '/' . ltrim($line, '/')];
                foreach ($candidates as $candidate) {{
                    if (is_file($candidate)) {{
                        $resolved = realpath($candidate) ?: $candidate;
                        if (!isset($seen[$resolved])) {{
                            $seen[$resolved] = true;
                            $files[] = $resolved;
                        }}
                        break;
                    }}
                }}
            }}
            sort($files);
        }} elseif ($filePath !== null) {{
            $candidates = [$filePath, $projectRoot . '/' . ltrim($filePath, '/'), $dir . '/' . ltrim($filePath, '/')];
            foreach ($candidates as $candidate) {{
                if (is_file($candidate)) {{
                    $files[] = realpath($candidate) ?: $candidate;
                    break;
                }}
            }}
            if (empty($files)) {{
                throw new \RuntimeException("CLINCH_FILE not found: {{$filePath}}");
            }}
        }} else {{
            if (!is_dir($dir)) {{
                return [];
            }}
            $iterator = new \RecursiveIteratorIterator(
                new \RecursiveDirectoryIterator($dir, \FilesystemIterator::SKIP_DOTS)
            );
            foreach ($iterator as $item) {{
                if ($item->isFile() && str_ends_with($item->getFilename(), '.clinch.json') && !str_ends_with($item->getFilename(), '.staging.json')) {{
                    $files[] = $item->getPathname();
                }}
            }}
            sort($files);
        }}

        $entries = [];
        $currentIndex = 0;
        foreach ($files as $path) {{
            $data = json_decode((string)file_get_contents($path), true, 512, JSON_THROW_ON_ERROR);
            $srcFile = strtolower((string)($data['source']['file'] ?? ''));
            if ($srcFile !== '' && !str_ends_with($srcFile, '.php')) {{
                continue;
            }}
            foreach ($data['targets'] ?? [] as $target) {{
                $isIsolated = !empty($target['process_isolation']);
                $includeTarget = match ($isoMode) {{
                    'in_process' => !$isIsolated,
                    'isolated' => $isIsolated,
                    default => true,
                }};
                foreach ($target['scenarios'] ?? [] as $scenario) {{
                    if ($includeTarget && ($index === null || $currentIndex === $index)) {{
                        $scenario['$target_id'] = $target['id'] ?? null;
                        $name = sprintf('[#%d] %s :: %s', $currentIndex, $target['id'], $scenario['name']);
                        $entries[$name] = [$path, $scenario];
                    }}
                    $currentIndex++;
                }}
            }}
        }}

        return $entries;
    }}
}}
"#,
            root_expr = root_expr,
            scenario_dir = scenario_dir.trim_start_matches('/')
        )
    }

    /// PHPUnit < 10 variant: uses the `@dataProvider` docblock instead of the `#[DataProvider]` attribute.
    pub fn generate_phpunit_bridge_legacy(scenario_dir: &str) -> String {
        Self::generate_phpunit_bridge_legacy_with_depth(scenario_dir, 1)
    }

    pub fn generate_phpunit_bridge_legacy_with_depth(
        scenario_dir: &str,
        bridge_depth: usize,
    ) -> String {
        Self::generate_phpunit_bridge_with_depth(scenario_dir, bridge_depth).replace(
            "#[DataProvider('scenarioProvider')]",
            "/**\n     * @dataProvider scenarioProvider\n     */",
        )
    }

    /// Plain-JavaScript (CommonJS) Jest bridge for repos without TypeScript/Babel-TS support.
    pub fn generate_jest_js_bridge(scenario_dir: &str) -> String {
        Self::generate_jest_js_bridge_with_depth(scenario_dir, 1)
    }

    pub fn generate_jest_js_bridge_with_depth(scenario_dir: &str, bridge_depth: usize) -> String {
        let project_root_expr = js_project_root_expr(bridge_depth);
        let scenario_dir_expr = js_scenario_dir_expr(bridge_depth, scenario_dir);
        format!(
            r#"const fs = require('node:fs');
const path = require('node:path');
const {{ executeClinchScenario, flushAllRecordings }} = require('@clinch/jest');

function collectScenarios(dir, fileFilter, indexFilter, filesManifest) {{
  const files = [];
  if (filesManifest && fs.existsSync(filesManifest)) {{
    const projectRoot = {project_root_expr};
    const seen = new Set();
    for (const rawLine of fs.readFileSync(filesManifest, 'utf-8').split(/\r?\n/)) {{
      const line = rawLine.trim();
      if (!line) continue;
      const candidates = [line, path.resolve(projectRoot, line), path.resolve(dir, line)];
      const found = candidates.find(c => fs.existsSync(c) && fs.statSync(c).isFile());
      if (found) {{
        const resolved = path.resolve(found);
        if (!seen.has(resolved)) {{
          seen.add(resolved);
          files.push(resolved);
        }}
      }}
    }}
    files.sort();
  }} else if (fileFilter) {{
    const projectRoot = {project_root_expr};
    const candidates = [fileFilter, path.resolve(projectRoot, fileFilter), path.resolve(dir, fileFilter)];
    const found = candidates.find(c => fs.existsSync(c) && fs.statSync(c).isFile());
    if (!found) {{
      throw new Error(`CLINCH_FILE not found: ${{fileFilter}}`);
    }}
    files.push(found);
  }} else if (fs.existsSync(dir)) {{
    function walk(current) {{
      for (const entry of fs.readdirSync(current, {{ withFileTypes: true }})) {{
        const full = path.join(current, entry.name);
        if (entry.isDirectory()) {{
          walk(full);
        }} else if (entry.isFile() && entry.name.endsWith('.clinch.json') && !entry.name.endsWith('.staging.json')) {{
          files.push(full);
        }}
      }}
    }}
    walk(dir);
    files.sort();
  }}

  const results = [];
  let currentIndex = 0;
  for (const full of files) {{
    const content = JSON.parse(fs.readFileSync(full, 'utf-8'));
    const srcFile = ((content.source && content.source.file) || '').toLowerCase();
    if (srcFile && !/\.(?:[mc]?[jt]sx?)$/.test(srcFile)) {{
      continue;
    }}
    for (const target of content.targets || []) {{
      for (const scenario of target.scenarios || []) {{
        if (indexFilter === undefined || currentIndex === indexFilter) {{
          results.push([`[#${{currentIndex}}] ${{target.id}} :: ${{scenario.name}}`, {{ ...scenario, $target_id: target.id }}, full]);
        }}
        currentIndex++;
      }}
    }}
  }}
  return results;
}}

const scenarioDir = {scenario_dir_expr};
const fileFilter = process.env.CLINCH_FILE || undefined;
const filesManifest = process.env.CLINCH_FILES || undefined;
const indexFilter = process.env.CLINCH_INDEX !== undefined && process.env.CLINCH_INDEX !== ''
  ? Number.parseInt(process.env.CLINCH_INDEX, 10)
  : undefined;
const allScenarios = collectScenarios(scenarioDir, fileFilter, Number.isNaN(indexFilter) ? undefined : indexFilter, filesManifest);
const scenarios = process.env.CLINCH_RECORD ? allScenarios : allScenarios.filter(([, s]) => !s.skipped);
const skippedScenarios = process.env.CLINCH_RECORD ? [] : allScenarios.filter(([, s]) => Boolean(s.skipped));

describe('Clinch Scenarios', () => {{
  afterAll(() => {{
    if (typeof flushAllRecordings === 'function') flushAllRecordings();
  }});

  if (scenarios.length > 0) {{
    it.each(scenarios)('%s', async (_name, scenario, file) => {{
      await executeClinchScenario(file, scenario, {{
        expect,
        loadModule: (p) => Promise.resolve(require(p)),
      }});
    }});
  }}
  for (const [skipName] of skippedScenarios) {{
    it.skip(skipName, () => {{}});
  }}
}});
"#,
            project_root_expr = project_root_expr,
            scenario_dir_expr = scenario_dir_expr
        )
    }

    /// Generates TypeScript / Vitest / Jest test bridge with test.each
    /// Supports targeted execution via CLINCH_FILE and optional CLINCH_INDEX env vars.
    pub fn generate_ts_bridge(scenario_dir: &str, is_vitest: bool) -> String {
        Self::generate_ts_bridge_with_depth(scenario_dir, is_vitest, 1)
    }

    pub fn generate_ts_bridge_with_depth(
        scenario_dir: &str,
        is_vitest: bool,
        bridge_depth: usize,
    ) -> String {
        let project_root_expr = js_project_root_expr(bridge_depth);
        let scenario_dir_expr = js_scenario_dir_expr(bridge_depth, scenario_dir);
        let runner_import = if is_vitest {
            "import { describe, it, expect, vi } from 'vitest';\nimport { afterAll } from 'vitest';"
        } else {
            "// Jest globals\n/* global describe, it, expect, afterAll */"
        };
        let load_module_expr = if is_vitest {
            "(p: string) => vi.importActual(p)"
        } else {
            "(p: string) => Promise.resolve(require(p))"
        };

        format!(
            r#"{runner_import}
import * as fs from 'node:fs';
import * as path from 'node:path';
import {{ executeClinchScenario, flushAllRecordings }} from '@clinch/jest';

function collectScenarios(dir: string, fileFilter?: string, indexFilter?: number, filesManifest?: string): Array<[string, any, string]> {{
  const files: string[] = [];
  if (filesManifest && fs.existsSync(filesManifest)) {{
    const projectRoot = {project_root_expr};
    const seen = new Set<string>();
    for (const rawLine of fs.readFileSync(filesManifest, 'utf-8').split(/\r?\n/)) {{
      const line = rawLine.trim();
      if (!line) continue;
      const candidates = [line, path.resolve(projectRoot, line), path.resolve(dir, line)];
      const found = candidates.find(c => fs.existsSync(c) && fs.statSync(c).isFile());
      if (found) {{
        const resolved = path.resolve(found);
        if (!seen.has(resolved)) {{
          seen.add(resolved);
          files.push(resolved);
        }}
      }}
    }}
    files.sort();
  }} else if (fileFilter) {{
    const projectRoot = {project_root_expr};
    const candidates = [fileFilter, path.resolve(projectRoot, fileFilter), path.resolve(dir, fileFilter)];
    const found = candidates.find(c => fs.existsSync(c) && fs.statSync(c).isFile());
    if (!found) {{
      throw new Error(`CLINCH_FILE not found: ${{fileFilter}}`);
    }}
    files.push(found);
  }} else if (fs.existsSync(dir)) {{
    function walk(current: string) {{
      for (const entry of fs.readdirSync(current, {{ withFileTypes: true }})) {{
        const full = path.join(current, entry.name);
        if (entry.isDirectory()) {{
          walk(full);
        }} else if (entry.isFile() && entry.name.endsWith('.clinch.json') && !entry.name.endsWith('.staging.json')) {{
          files.push(full);
        }}
      }}
    }}
    walk(dir);
    files.sort();
  }}

  const results: Array<[string, any, string]> = [];
  let currentIndex = 0;
  for (const full of files) {{
    const content = JSON.parse(fs.readFileSync(full, 'utf-8'));
    const srcFile = ((content.source && content.source.file) || '').toLowerCase();
    if (srcFile && !/\.(?:[mc]?[jt]sx?)$/.test(srcFile)) {{
      continue;
    }}
    for (const target of content.targets || []) {{
      for (const scenario of target.scenarios || []) {{
        if (indexFilter === undefined || currentIndex === indexFilter) {{
          results.push([`[#${{currentIndex}}] ${{target.id}} :: ${{scenario.name}}`, {{ ...scenario, $target_id: target.id }}, full]);
        }}
        currentIndex++;
      }}
    }}
  }}
  return results;
}}

const scenarioDir = {scenario_dir_expr};
const fileFilter = process.env.CLINCH_FILE || undefined;
const filesManifest = process.env.CLINCH_FILES || undefined;
const indexFilter = process.env.CLINCH_INDEX !== undefined && process.env.CLINCH_INDEX !== ''
  ? Number.parseInt(process.env.CLINCH_INDEX, 10)
  : undefined;
const allScenarios = collectScenarios(scenarioDir, fileFilter, Number.isNaN(indexFilter) ? undefined : indexFilter, filesManifest);
const scenarios = process.env.CLINCH_RECORD ? allScenarios : allScenarios.filter(([, s]) => !s.skipped);
const skippedScenarios = process.env.CLINCH_RECORD ? [] : allScenarios.filter(([, s]) => Boolean(s.skipped));

describe('Clinch Scenarios', () => {{
  afterAll(() => {{
    if (typeof flushAllRecordings === 'function') flushAllRecordings();
  }});

  if (scenarios.length > 0) {{
    it.each(scenarios)('%s', async (_name, scenario, file) => {{
      await executeClinchScenario(file, scenario, {{
        expect,
        loadModule: {load_module_expr},
      }});
    }});
  }}
  for (const [skipName] of skippedScenarios) {{
    it.skip(skipName, () => {{}});
  }}
}});
"#,
            runner_import = runner_import,
            load_module_expr = load_module_expr,
            project_root_expr = project_root_expr,
            scenario_dir_expr = scenario_dir_expr
        )
    }

    /// Generates built-in Node.js test runner (`node --test`) ESM bridge
    /// Supports targeted execution via CLINCH_FILE and optional CLINCH_INDEX env vars.
    pub fn generate_node_bridge(scenario_dir: &str) -> String {
        Self::generate_node_bridge_with_depth(scenario_dir, 1)
    }

    pub fn generate_node_bridge_with_depth(scenario_dir: &str, bridge_depth: usize) -> String {
        let project_root_expr = js_project_root_expr(bridge_depth);
        let scenario_dir_expr = js_scenario_dir_expr(bridge_depth, scenario_dir);
        format!(
            r#"import {{ describe, it, after }} from 'node:test';
import * as fs from 'node:fs';
import * as path from 'node:path';
import {{ createRequire }} from 'node:module';
import {{ fileURLToPath, pathToFileURL }} from 'node:url';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const require = createRequire(import.meta.url);

let executeClinchScenario;
let flushAllRecordings;
try {{
  ({{ executeClinchScenario, flushAllRecordings }} = require('@clinch/jest'));
}} catch (_) {{
  const fallback = process.env.CLINCH_JS_HYDRATOR || '/tmp/clinch-js-hydrator/index.js';
  ({{ executeClinchScenario, flushAllRecordings }} = require(fallback));
}}

function collectScenarios(dir, fileFilter, indexFilter, filesManifest) {{
  const files = [];
  if (filesManifest && fs.existsSync(filesManifest)) {{
    const projectRoot = {project_root_expr};
    const seen = new Set();
    for (const rawLine of fs.readFileSync(filesManifest, 'utf-8').split(/\r?\n/)) {{
      const line = rawLine.trim();
      if (!line) continue;
      const candidates = [line, path.resolve(projectRoot, line), path.resolve(dir, line)];
      const found = candidates.find(c => fs.existsSync(c) && fs.statSync(c).isFile());
      if (found) {{
        const resolved = path.resolve(found);
        if (!seen.has(resolved)) {{
          seen.add(resolved);
          files.push(resolved);
        }}
      }}
    }}
    files.sort();
  }} else if (fileFilter) {{
    const projectRoot = {project_root_expr};
    const candidates = [fileFilter, path.resolve(projectRoot, fileFilter), path.resolve(dir, fileFilter)];
    const found = candidates.find(c => fs.existsSync(c) && fs.statSync(c).isFile());
    if (!found) {{
      throw new Error(`CLINCH_FILE not found: ${{fileFilter}}`);
    }}
    files.push(found);
  }} else if (fs.existsSync(dir)) {{
    function walk(current) {{
      for (const entry of fs.readdirSync(current, {{ withFileTypes: true }})) {{
        const full = path.join(current, entry.name);
        if (entry.isDirectory()) {{
          walk(full);
        }} else if (entry.isFile() && entry.name.endsWith('.clinch.json') && !entry.name.endsWith('.staging.json')) {{
          files.push(full);
        }}
      }}
    }}
    walk(dir);
    files.sort();
  }}

  const results = [];
  let currentIndex = 0;
  for (const full of files) {{
    const content = JSON.parse(fs.readFileSync(full, 'utf-8'));
    const srcFile = ((content.source && content.source.file) || '').toLowerCase();
    if (srcFile && !/\.(?:[mc]?[jt]sx?)$/.test(srcFile)) {{
      continue;
    }}
    for (const target of content.targets || []) {{
      for (const scenario of target.scenarios || []) {{
        if (indexFilter === undefined || currentIndex === indexFilter) {{
          results.push([`[#${{currentIndex}}] ${{target.id}} :: ${{scenario.name}}`, {{ ...scenario, $target_id: target.id }}, full]);
        }}
        currentIndex++;
      }}
    }}
  }}
  return results;
}}

const scenarioDir = {scenario_dir_expr};
const fileFilter = process.env.CLINCH_FILE || undefined;
const filesManifest = process.env.CLINCH_FILES || undefined;
const indexFilter = process.env.CLINCH_INDEX !== undefined && process.env.CLINCH_INDEX !== ''
  ? Number.parseInt(process.env.CLINCH_INDEX, 10)
  : undefined;
const scenarios = collectScenarios(scenarioDir, fileFilter, Number.isNaN(indexFilter) ? undefined : indexFilter, filesManifest);

describe('Clinch Scenarios', () => {{
  after(() => {{
    if (typeof flushAllRecordings === 'function') flushAllRecordings();
  }});

  for (const [name, scenario, file] of scenarios) {{
    if (!process.env.CLINCH_RECORD && scenario.skipped) {{
      it(name, {{ skip: scenario.skip_reason || true }}, () => {{}});
    }} else {{
      it(name, async () => {{
        await executeClinchScenario(file, scenario, {{
          loadModule: (p) => import(pathToFileURL(p).href),
        }});
      }});
    }}
  }}
}});
"#,
            project_root_expr = project_root_expr,
            scenario_dir_expr = scenario_dir_expr
        )
    }

    /// Generates PHPUnit bridge importing an offline vendored hydrator autoloader.
    pub fn generate_phpunit_bridge_vendored(scenario_dir: &str, relative_autoload_path: &str) -> String {
        Self::generate_phpunit_bridge_vendored_with_depth(scenario_dir, relative_autoload_path, 1)
    }

    pub fn generate_phpunit_bridge_vendored_with_depth(
        scenario_dir: &str,
        relative_autoload_path: &str,
        bridge_depth: usize,
    ) -> String {
        let rel = relative_autoload_path.trim_start_matches('/');
        let ns_with_autoload = format!("namespace Tests;\n\nrequire_once __DIR__ . '/{}';\n", rel);
        Self::generate_phpunit_bridge_with_depth(scenario_dir, bridge_depth)
            .replacen("namespace Tests;\n", &ns_with_autoload, 1)
    }

    /// Generates plain-JS Jest bridge importing an offline vendored hydrator.
    pub fn generate_jest_js_bridge_vendored(scenario_dir: &str, relative_hydrator_path: &str) -> String {
        Self::generate_jest_js_bridge_vendored_with_depth(scenario_dir, relative_hydrator_path, 1)
    }

    pub fn generate_jest_js_bridge_vendored_with_depth(
        scenario_dir: &str,
        relative_hydrator_path: &str,
        bridge_depth: usize,
    ) -> String {
        let spec = Self::relative_js_specifier(relative_hydrator_path);
        Self::generate_jest_js_bridge_with_depth(scenario_dir, bridge_depth)
            .replacen("require('@clinch/jest')", &format!("require('{}')", spec), 1)
    }

    /// Generates TypeScript Vitest/Jest bridge importing an offline vendored hydrator.
    pub fn generate_ts_bridge_vendored(
        scenario_dir: &str,
        is_vitest: bool,
        relative_hydrator_path: &str,
    ) -> String {
        Self::generate_ts_bridge_vendored_with_depth(scenario_dir, is_vitest, relative_hydrator_path, 1)
    }

    pub fn generate_ts_bridge_vendored_with_depth(
        scenario_dir: &str,
        is_vitest: bool,
        relative_hydrator_path: &str,
        bridge_depth: usize,
    ) -> String {
        let spec = Self::relative_js_specifier(relative_hydrator_path);
        Self::generate_ts_bridge_with_depth(scenario_dir, is_vitest, bridge_depth)
            .replacen("from '@clinch/jest'", &format!("from '{}'", spec), 1)
    }

    /// Generates Node built-in test runner bridge importing an offline vendored hydrator.
    pub fn generate_node_bridge_vendored(scenario_dir: &str, relative_hydrator_path: &str) -> String {
        Self::generate_node_bridge_vendored_with_depth(scenario_dir, relative_hydrator_path, 1)
    }

    pub fn generate_node_bridge_vendored_with_depth(
        scenario_dir: &str,
        relative_hydrator_path: &str,
        bridge_depth: usize,
    ) -> String {
        let spec = Self::relative_js_specifier(relative_hydrator_path);
        Self::generate_node_bridge_with_depth(scenario_dir, bridge_depth)
            .replacen("require('@clinch/jest')", &format!("require('{}')", spec), 1)
    }

    fn relative_js_specifier(rel: &str) -> String {
        let trimmed = rel.trim();
        if trimmed.starts_with("./") || trimmed.starts_with("../") || trimmed.starts_with('/') {
            trimmed.to_string()
        } else {
            format!("./{}", trimmed)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::EntrypointScaffolder;

    #[test]
    fn test_vendored_bridges_rewrite_hydrator_imports() {
        let php = EntrypointScaffolder::generate_phpunit_bridge_vendored(
            "tests/scenarios",
            "_clinch/php/autoload.php",
        );
        assert!(php.contains("require_once __DIR__ . '/_clinch/php/autoload.php';"));
        assert!(php.contains("#[DataProvider('scenarioProvider')]"));
        let ns_pos = php.find("namespace Tests;").expect("namespace Tests");
        let req_pos = php.find("require_once").expect("require_once");
        assert!(ns_pos < req_pos, "require_once must come after namespace Tests;");

        let jest_js = EntrypointScaffolder::generate_jest_js_bridge_vendored(
            "tests/scenarios",
            "_clinch/js/index.js",
        );
        assert!(jest_js.contains("require('./_clinch/js/index.js')"));
        assert!(!jest_js.contains("require('@clinch/jest')"));

        let ts_vitest = EntrypointScaffolder::generate_ts_bridge_vendored(
            "tests/scenarios",
            true,
            "_clinch/js/index.js",
        );
        assert!(ts_vitest.contains("from './_clinch/js/index.js'"));
        assert!(!ts_vitest.contains("from '@clinch/jest'"));

        let node_esm = EntrypointScaffolder::generate_node_bridge_vendored(
            "tests/scenarios",
            "../tests/_clinch/js/index.js",
        );
        assert!(node_esm.contains("require('../tests/_clinch/js/index.js')"));
        assert!(!node_esm.contains("require('@clinch/jest')"));
    }

    #[test]
    fn test_bridges_use_extension_allowlist_for_polyglot_repos() {
        let php = EntrypointScaffolder::generate_phpunit_bridge("tests/scenarios");
        assert!(php.contains("!str_ends_with($srcFile, '.php')"));

        let jest_js = EntrypointScaffolder::generate_jest_js_bridge("tests/scenarios");
        assert!(jest_js.contains(r"!/\.(?:[mc]?[jt]sx?)$/.test(srcFile)"));

        let ts_vitest = EntrypointScaffolder::generate_ts_bridge("tests/scenarios", true);
        assert!(ts_vitest.contains(r"!/\.(?:[mc]?[jt]sx?)$/.test(srcFile)"));

        let node_esm = EntrypointScaffolder::generate_node_bridge("tests/scenarios");
        assert!(node_esm.contains(r"!/\.(?:[mc]?[jt]sx?)$/.test(srcFile)"));
    }

    #[test]
    fn test_bridge_project_root_depth_0_1_2() {
        let php0 = EntrypointScaffolder::generate_phpunit_bridge_with_depth("tests/scenarios", 0);
        assert!(php0.contains("$projectRoot = __DIR__;"));
        let php2 = EntrypointScaffolder::generate_phpunit_bridge_with_depth("tests/scenarios", 2);
        assert!(php2.contains("$projectRoot = dirname(__DIR__, 2);"));

        let ts0 = EntrypointScaffolder::generate_ts_bridge_with_depth("tests/scenarios", false, 0);
        assert!(ts0.contains("const projectRoot = __dirname;"));
        assert!(ts0.contains("const scenarioDir = path.resolve(__dirname, 'tests/scenarios');"));
        let ts2 = EntrypointScaffolder::generate_ts_bridge_with_depth("tests/scenarios", true, 2);
        assert!(ts2.contains("const projectRoot = path.resolve(__dirname, '../..');"));
        assert!(ts2.contains("const scenarioDir = path.resolve(__dirname, '../../tests/scenarios');"));

        let node2 = EntrypointScaffolder::generate_node_bridge_with_depth("tests/scenarios", 2);
        assert!(node2.contains("const scenarioDir = path.resolve(__dirname, '../../tests/scenarios');"));
    }

    #[test]
    fn test_bridges_support_clinch_files_manifest() {
        let php = EntrypointScaffolder::generate_phpunit_bridge("tests/scenarios");
        assert!(php.contains("CLINCH_FILES"));
        assert!(php.contains("filesManifest"));

        let jest_js = EntrypointScaffolder::generate_jest_js_bridge("tests/scenarios");
        assert!(jest_js.contains("CLINCH_FILES"));
        assert!(jest_js.contains("filesManifest"));

        let ts_vitest = EntrypointScaffolder::generate_ts_bridge("tests/scenarios", true);
        assert!(ts_vitest.contains("CLINCH_FILES"));
        assert!(ts_vitest.contains("filesManifest"));

        let node_esm = EntrypointScaffolder::generate_node_bridge("tests/scenarios");
        assert!(node_esm.contains("CLINCH_FILES"));
        assert!(node_esm.contains("filesManifest"));
    }

    #[test]
    fn test_bridges_support_isolation_mode_and_skipped_scenarios() {
        let php = EntrypointScaffolder::generate_phpunit_bridge("tests/scenarios");
        assert!(php.contains("CLINCH_ISOLATION_MODE"));
        assert!(php.contains("process_isolation"));

        let ts_jest = EntrypointScaffolder::generate_ts_bridge("tests/scenarios", false);
        assert!(ts_jest.contains("it.each(scenarios)"));
        assert!(ts_jest.contains("skippedScenarios"));
        assert!(ts_jest.contains("it.skip(skipName"));

        let jest_js = EntrypointScaffolder::generate_jest_js_bridge("tests/scenarios");
        assert!(jest_js.contains("it.skip(skipName"));

        let node_esm = EntrypointScaffolder::generate_node_bridge("tests/scenarios");
        assert!(node_esm.contains("scenario.skipped"));
        assert!(node_esm.contains("skip: scenario.skip_reason"));
    }
}
