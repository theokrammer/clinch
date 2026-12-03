use std::collections::BTreeMap;
use std::path::Path;

use clinch_core::project_index::ProjectIndex;
use clinch_core::{
    DetectedSideEffect, FactorySignature, MockCallHint, ParameterDefinition, ScenarioDocument,
};
use thiserror::Error;

mod analyzer;
mod ast_extract;
mod constraints;
mod inline_branches;
mod mago_parse;
mod metadata;

#[derive(Error, Debug)]
pub enum ExtractorError {
    #[error("Parse error: {0}")]
    ParseError(String),
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone)]
pub struct PhpClassMetadata {
    pub namespace: String,
    pub class_name: String,
    pub is_abstract: bool,
    pub implements: Vec<String>,
    pub private_constructor: bool,
    pub constructor_params: Vec<ParameterDefinition>,
    pub static_factories: Vec<FactorySignature>,
    pub public_properties: Vec<String>,
    pub methods: Vec<PhpMethodMetadata>,
    pub ctor_calls_exit: bool,
    pub requires_fallback: bool,
}

#[derive(Debug, Clone)]
pub struct PhpMethodMetadata {
    pub name: String,
    pub is_static: bool,
    pub is_public: bool,
    pub parameters: Vec<ParameterDefinition>,
    pub return_type: Option<String>,
    pub returned_callable_params: Vec<ParameterDefinition>,
    pub detected_side_effects: Vec<DetectedSideEffect>,
    pub throws: Vec<String>,
    pub relational_constraints: Vec<String>,
    pub sequential_mock_targets: Vec<String>,
    pub has_catch_block: bool,
    pub calls_exit: bool,
    pub emitted_events: Vec<String>,
    pub ctor_constraints: BTreeMap<String, Vec<String>>,
    pub reads_props: Vec<String>,
    pub writes_props: Vec<String>,
    pub mock_call_hints: Vec<MockCallHint>,
    pub line_range: Option<[usize; 2]>,
    pub required_env_vars: Vec<String>,
    pub required_constants: Vec<String>,
}

pub struct PhpExtractor;

impl PhpExtractor {
    pub fn extract_source(file_path: &str, content: &str) -> Result<ScenarioDocument, ExtractorError> {
        ast_extract::extract_source_with_mago(file_path, content)
    }

    pub fn parse_php_functions(content: &str) -> Vec<(String, PhpMethodMetadata)> {
        ast_extract::parse_php_functions_with_mago(content)
    }

    pub fn parse_php(content: &str) -> Result<Vec<PhpClassMetadata>, ExtractorError> {
        ast_extract::parse_php_with_mago(content)
    }

    pub fn index_project_metadata(
        index: &mut ProjectIndex,
        project_dir: Option<&Path>,
        source_file: &str,
        content: &str,
    ) {
        metadata::index_php_project_metadata(index, project_dir, source_file, content);
    }

    pub fn harvest_defines(
        index: &mut ProjectIndex,
        content: &str,
        project_dir: Option<&Path>,
    ) {
        metadata::harvest_php_defines_ast(index, content, project_dir);
    }

    pub fn find_inline_branch_lines(content: &str) -> std::collections::HashSet<usize> {
        inline_branches::find_inline_branch_lines(content)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_php_line_ranges_and_structural_sample_hardening() {
        let src = "<?php\nnamespace A;\nclass K {\n    public function a(string $u): string {\n        if (strpos($u, '\\\\') !== false) {\n            throw new \\Exception('x');\n        }\n        return $u;\n    }\n    public function b(string $p): int {\n        return preg_match($p, 'x');\n    }\n    public function c(string $fromRegexp): string {\n        $match = 'preg_replace';\n        return $match($fromRegexp, 'y', 'x');\n    }\n}\n";
        let classes = PhpExtractor::parse_php(src).unwrap();
        let m = &classes[0].methods[0];
        assert_eq!(m.line_range, Some([4, 9]));
        let a = &m.parameters[0];
        assert!(!a.constraints.iter().any(|c| c.contains('\\')), "{:?}", a.constraints);
        let b = &classes[0].methods[1].parameters[0];
        assert!(b.constraints.iter().any(|c| c == "struct_sample:/test/"), "{:?}", b.constraints);
        let c = &classes[0].methods[2].parameters[0];
        assert!(c.constraints.iter().any(|x| x == "struct_sample:/test/"), "{:?}", c.constraints);
    }

    #[test]
    fn test_php_curl_exec_not_global_state_and_transitive_clock_read() {
        let src = "<?php\nnamespace App;\nclass Client {\n    public function fetch(string $u) {\n        return curl_exec($u);\n    }\n    public function shellRun(string $c) {\n        return exec($c);\n    }\n    public function stamp(): string {\n        return date('Y-m-d H:i:s');\n    }\n    public function greet(string $k): string {\n        if ($k === 'now') { return $this->current_time($k); }\n        return $k;\n    }\n    private function current_time(string $p): string {\n        return date('H:i', time());\n    }\n}\n";
        let doc = PhpExtractor::extract_source("app/Client.php", src).unwrap();
        let fetch = doc.targets.iter().find(|t| t.id.ends_with("::fetch")).unwrap();
        assert!(!fetch.detected_side_effects.iter().any(|e| !e.mockable), "{:?}", fetch.detected_side_effects);
        let shell = doc.targets.iter().find(|t| t.id.ends_with("::shellRun")).unwrap();
        assert!(shell.detected_side_effects.iter().any(|e| !e.mockable && e.target == "global.state"));
        let stamp = doc.targets.iter().find(|t| t.id.ends_with("::stamp")).unwrap();
        assert!(stamp.detected_side_effects.iter().any(|e| e.effect_type == "clock_read"));
        let greet = doc.targets.iter().find(|t| t.id.ends_with("::greet")).unwrap();
        assert!(greet.detected_side_effects.iter().any(|e| e.effect_type == "clock_read"));
    }

    #[test]
    fn test_php_extracts_required_constants_and_env_vars() {
        let src = "<?php\nnamespace App\\Controller;\nclass Portal {\n    public function __construct() {\n        $d = DB_SETTINGS;\n    }\n    public function run(): string {\n        $mode = getenv('APP_MODE');\n        if (defined('PORTAL') && PORTAL == 'FA') { return 'fa'; }\n        return $mode ?: PHP_EOL;\n    }\n}\n";
        let doc = PhpExtractor::extract_source("app/Portal.php", src).unwrap();
        let run = &doc.targets[0];
        assert!(run.required_constants.contains(&"DB_SETTINGS".to_string()), "{:?}", run.required_constants);
        assert!(run.required_constants.contains(&"PORTAL".to_string()), "{:?}", run.required_constants);
        assert!(run.required_constants.contains(&"PORTAL=FA".to_string()), "{:?}", run.required_constants);
        assert!(!run.required_constants.contains(&"PHP_EOL".to_string()), "{:?}", run.required_constants);
        assert!(run.required_env_vars.contains(&"APP_MODE".to_string()), "{:?}", run.required_env_vars);
    }

    #[test]
    fn test_php_class_property_constants_and_helper_propagation() {
        let src = "<?php\nnamespace app\\models\\dwh\\helpers;\nclass ChartHelper {\n    public $projectID = DWH_PROJECT_ID;\n    public $colors = [DEFAULT_CHART_COLOR ?? '#0065ad'];\n    public function render(): array {\n        $token = $this->secretToken();\n        return [$this->projectID, $this->colors, $token];\n    }\n    private function secretToken(): string {\n        return $this->loadFromEnv();\n    }\n    private function loadFromEnv(): string {\n        return getenv('DWH_TOKEN') ?: DWH_DATASET_ID;\n    }\n}\n";
        let doc = PhpExtractor::extract_source("app/models/dwh/helpers/ChartHelper.php", src).unwrap();
        let render = doc.targets.iter().find(|t| t.id.ends_with("::render")).unwrap();
        assert!(render.required_constants.contains(&"DWH_PROJECT_ID".to_string()), "{:?}", render.required_constants);
        assert!(render.required_constants.contains(&"DEFAULT_CHART_COLOR".to_string()), "{:?}", render.required_constants);
        assert!(render.required_constants.contains(&"DWH_DATASET_ID".to_string()), "{:?}", render.required_constants);
        assert!(render.required_env_vars.contains(&"DWH_TOKEN".to_string()), "{:?}", render.required_env_vars);
    }

    #[test]
    fn test_php_variadic_private_ctor_match_and_phpdoc() {
        let code = r#"<?php
namespace Yiisoft\Router;

use Psr\Http\Message\ResponseInterface;

final class MatchingResult
{
    private function __construct(private readonly ?Route $route) {}

    public static function fromSuccess(Route $route, array $arguments): self
    {
        return new self($route);
    }

    public static function fromFailure(array $methods): self
    {
        return new self(null);
    }

    public function getData(string $key): mixed
    {
        return match ($key) {
            'name' => 'x',
            'pattern' => '/a',
            'hosts' => [],
            default => null,
        };
    }

    /**
     * @param Route|Group ...$routes
     */
    public function addRoute(Route|Group ...$routes): self
    {
        return $this;
    }
}
"#;
        let doc = PhpExtractor::extract_source("src/MatchingResult.php", code).unwrap();
        let get_data = doc.targets.iter().find(|t| t.id == "Yiisoft\\Router\\MatchingResult::getData").unwrap();
        assert!(get_data.signature.private_constructor);
        assert_eq!(get_data.signature.static_factories.len(), 2);
        assert!(get_data.signature.parameters[0].constraints.contains(&"eq:name".to_string()));
        assert!(get_data.signature.parameters[0].constraints.contains(&"eq:pattern".to_string()));

        let add_route = doc.targets.iter().find(|t| t.id == "Yiisoft\\Router\\MatchingResult::addRoute").unwrap();
        assert_eq!(add_route.signature.parameters[0].name, "routes");
        assert!(add_route.signature.parameters[0].constraints.contains(&"variadic".to_string()));
    }

    #[test]
    fn test_php_standalone_functions_and_rng_side_effects() {
        let code = r#"<?php
namespace Ramsey\Uuid;

function uuid4(): string
{
    return bin2hex(random_bytes(16));
}

final class ByteString
{
    public static function fromRandom(int $length = 16): self
    {
        return new self();
    }
}
"#;
        let doc = PhpExtractor::extract_source("src/functions.php", code).unwrap();
        let fn_target = doc.targets.iter().find(|t| t.id == "Ramsey\\Uuid\\uuid4").unwrap();
        assert_eq!(fn_target.kind, clinch_core::ir::TargetKind::Function);
        assert!(fn_target.detected_side_effects.iter().any(|e| e.effect_type == "rng"));

        let from_random = doc.targets.iter().find(|t| t.id == "Ramsey\\Uuid\\ByteString::fromRandom").unwrap();
        assert!(from_random.detected_side_effects.iter().any(|e| e.effect_type == "rng"));
    }

    #[test]
    fn test_php_static_constraint_mechanisms_length_regex_lookup_and_forwarding() {
        let code = r#"<?php
namespace Demo;

final class Urn
{
    private const REGEXP_URN_PARTS = '/^urn:(?<nid>[a-z0-9](?:[a-z0-9-]{0,30}[a-z0-9])?):(?<nss>.*?)$/xi';

    private function __construct(private string $bytes)
    {
        if (strlen($this->bytes) !== 16) {
            throw new \InvalidArgumentException('must be 16 bytes');
        }
    }

    public static function new(string $urn): self
    {
        return self::fromString($urn);
    }

    public static function fromString(string $urn): self
    {
        1 === preg_match(self::REGEXP_URN_PARTS, $urn, $matches) || throw new \RuntimeException('bad');
        return new self('0000000000000000');
    }

    public static function of(int|string $amount, string $currency, Context $ctx = new DefaultContext()): self
    {
        if (!isset($this->currencyData[$currency])) {
            throw new \RuntimeException('unknown');
        }
        return new self('0000000000000000');
    }
}
"#;
        let doc = PhpExtractor::extract_source("src/Urn.php", code).unwrap();
        let from_str = doc.targets.iter().find(|t| t.id == "Demo\\Urn::fromString").unwrap();
        assert!(from_str.signature.parameters[0].constraints.contains(&"valid:urn:aa:a".to_string()));
        assert!(from_str.signature.parameters[0].constraints.contains(&"eq:urn:aa:a".to_string()));
        assert!(from_str.signature.constructor_args[0].constraints.contains(&"length == 16".to_string()));

        let new_fn = doc.targets.iter().find(|t| t.id == "Demo\\Urn::new").unwrap();
        assert!(new_fn.signature.parameters[0].constraints.contains(&"forward:Urn::fromString:0".to_string()));

        // Verify balanced-paren default initializer `= new DefaultContext()` in `of(...)` was parsed as both target and static factory
        let of_fn = doc.targets.iter().find(|t| t.id == "Demo\\Urn::of").unwrap();
        assert_eq!(of_fn.signature.parameters.len(), 3);
        assert!(of_fn.signature.parameters[1].constraints.contains(&"lookup_key:currencyData".to_string()));
        assert!(of_fn.signature.static_factories.iter().any(|f| f.name == "of"));
    }

    #[test]
    fn test_php_relational_compound_loop_events_and_sequential_mocks() {
        let code = r#"<?php
namespace Billing;

class RangeProcessor
{
    public function __construct(private RateClient $client, private string $mode = 'fast') {}

    public function evaluate(int $start, int $end, array $items): int
    {
        if ($start > 0 && $end > 0) {
            if ($start >= $end) {
                throw new \InvalidArgumentException('bad range');
            }
        }
        $sum = 0;
        try {
            foreach ($items as $item) {
                $sum += $this->client->fetch($item);
            }
            $this->dispatcher->dispatch(new RangeEvaluated());
        } catch (\Throwable $e) {
            return 0;
        }
        if ($this->mode === 'strict') {
            return $sum + 1;
        }
        return $sum;
    }
}
"#;
        let doc = PhpExtractor::extract_source("src/RangeProcessor.php", code).unwrap();
        let t = &doc.targets[0];
        assert!(t.has_catch_block);
        assert!(t.emitted_events.contains(&"RangeEvaluated".to_string()));
        assert!(t.sequential_mock_targets.contains(&"client.fetch".to_string()));
        assert!(t.relational_constraints.contains(&"rel:start>=end".to_string()));
        assert!(t.relational_constraints.contains(&"compound:start > 0&&end > 0".to_string()));
        assert!(t.signature.parameters[0].constraints.contains(&"cmp:>:0".to_string()));
        assert!(t.signature.parameters[2].constraints.contains(&"loop_iter".to_string()));
        assert!(t.signature.constructor_args[1].constraints.contains(&"eq:strict".to_string()));
    }

    #[test]
    fn test_php_reads_and_writes_props_excludes_deps() {
        let code = r#"<?php
class Channel {
    private bool $connected = false;
    public function __construct(private TransportClient $client) {}
    public function open(): void {
        $this->connected = true;
        $this->client->connect();
    }
    public function send(string $msg): bool {
        if (!$this->connected) {
            return false;
        }
        return $this->client->write($msg);
    }
}
"#;
        let doc = PhpExtractor::extract_source("src/Channel.php", code).unwrap();
        let open_t = doc.targets.iter().find(|t| t.id == "Channel::open").unwrap();
        assert!(open_t.writes_props.contains(&"connected".to_string()));
        assert!(!open_t.writes_props.contains(&"client".to_string()));

        let send_t = doc.targets.iter().find(|t| t.id == "Channel::send").unwrap();
        assert!(send_t.reads_props.contains(&"connected".to_string()));
        assert!(!send_t.reads_props.contains(&"client".to_string()));
    }

    #[test]
    fn test_php_nested_compound_arith_seams_and_mock_hints() {
        let code = r#"<?php
class OrderProcessor {
    public function __construct(private RepoInterface $repo, private LoggerInterface $logger) {}

    public function handle(int $a, int $b, int $c): bool {
        if (($a > 0 && $b > 0) || $c > 10) {
            $first = $this->repo->find('A');
            $second = $this->repo->find('B');
        }
        if ($a + $b > $c) {
            $cfg = file_get_contents('app.conf');
            $raw = curl_exec($ch);
        }
        $buf = [];
        $this->repo->fill($buf);
        $ok = $buf['loaded'];
        $this->logger->log('done');
        return true;
    }
}
"#;
        let doc = PhpExtractor::extract_source("src/OrderProcessor.php", code).unwrap();
        let t = &doc.targets[0];
        assert!(t.relational_constraints.iter().any(|c| c.starts_with("compound:(a > 0&&b > 0)||c > 10")));
        assert!(t.relational_constraints.iter().any(|c| c.starts_with("arith:") && c.contains("a + b > c")));
        assert!(t.detected_side_effects.iter().any(|e| e.effect_type == "fs_read" && e.target == "fs.read:app.conf"));
        assert!(t.detected_side_effects.iter().any(|e| e.effect_type == "http_call"));
        assert!(t.mock_call_hints.iter().any(|h| h.target == "repo.find" && h.literal_args == vec![serde_json::json!("A")]));
        assert!(t.mock_call_hints.iter().any(|h| h.target == "repo.find" && h.literal_args == vec![serde_json::json!("B")]));
        assert!(t.mock_call_hints.iter().any(|h| h.target == "logger.log" && h.unconditional));
        assert!(t.mock_call_hints.iter().any(|h| h.target == "repo.fill" && h.mutate_arg_index == Some(0) && h.mutate_prop.as_deref() == Some("loaded")));
    }

    #[test]
    fn test_php_abstract_class_skips_abstract_methods_and_unset_writes() {
        let code = r#"<?php
namespace App\Core;

use App\Contracts\HandlerInterface;

abstract class BaseRunner
{
    private array $cache = [];

    abstract public function execute(string $name): void;

    protected abstract function hook(): int;

    /**
     * Concrete abstract helper docblock mention should not skip this method.
     */
    public function reset(LocalHelper $helper): void
    {
        unset($this->cache['last']);
    }
}

final class ConcreteRunner extends BaseRunner
{
    public function execute(string $name): void {}
}
"#;
        let doc = PhpExtractor::extract_source("src/BaseRunner.php", code).unwrap();
        // Abstract methods skipped
        assert!(doc.targets.iter().all(|t| t.id != "App\\Core\\BaseRunner::execute"));
        assert!(doc.targets.iter().all(|t| t.id != "App\\Core\\BaseRunner::hook"));

        let reset = doc.targets.iter().find(|t| t.id == "App\\Core\\BaseRunner::reset").unwrap();
        assert!(reset.signature.is_abstract);
        assert!(reset.writes_props.contains(&"cache".to_string()));
        // Un-imported short name stays unprefixed (resolve_php_type behavior preserved)
        assert_eq!(reset.signature.parameters[0].param_type, "LocalHelper");

        let concrete = doc.targets.iter().find(|t| t.id == "App\\Core\\ConcreteRunner::execute").unwrap();
        assert!(!concrete.signature.is_abstract);
        assert_eq!(concrete.signature.implements, vec!["BaseRunner".to_string()]);
    }

    #[test]
    fn test_php_returned_callable_params_closure_arrow_and_docblock() {
        let code = r#"<?php
namespace Functional;

use App\Model\Item;

class Currier
{
    public function makeChecker(string $prefix): \Closure
    {
        return static function (string $value, int $minLen = 1) use ($prefix): bool {
            if ($minLen > 3 && $value === 'ok') {
                return true;
            }
            return str_starts_with($value, $prefix);
        };
    }

    public function makeMultiplier(): callable
    {
        return fn(int $x, Item $item): int => $x > 5 ? $x * 2 : $x;
    }

    /**
     * @return callable(Item $item, int): bool
     */
    public function makeFromDoc(): callable
    {
        return $this->delegate();
    }
}

function top_factory(): \Closure
{
    return function (string $s): int {
        return strlen($s) === 4 ? 1 : 0;
    };
}
"#;
        let doc = PhpExtractor::extract_source("src/Currier.php", code).unwrap();

        let checker = doc.targets.iter().find(|t| t.id == "Functional\\Currier::makeChecker").unwrap();
        assert_eq!(checker.signature.returned_callable_params.len(), 2);
        assert_eq!(checker.signature.returned_callable_params[0].name, "value");
        assert_eq!(checker.signature.returned_callable_params[0].param_type, "string");
        assert!(checker.signature.returned_callable_params[0].constraints.contains(&"eq:ok".to_string()));
        assert_eq!(checker.signature.returned_callable_params[1].name, "minLen");
        assert!(checker.signature.returned_callable_params[1].constraints.contains(&"cmp:>:3".to_string()));

        let mult = doc.targets.iter().find(|t| t.id == "Functional\\Currier::makeMultiplier").unwrap();
        assert_eq!(mult.signature.returned_callable_params.len(), 2);
        assert_eq!(mult.signature.returned_callable_params[0].name, "x");
        assert!(mult.signature.returned_callable_params[0].constraints.contains(&"cmp:>:5".to_string()));
        assert_eq!(mult.signature.returned_callable_params[1].name, "item");
        assert_eq!(mult.signature.returned_callable_params[1].param_type, "App\\Model\\Item");

        let from_doc = doc.targets.iter().find(|t| t.id == "Functional\\Currier::makeFromDoc").unwrap();
        assert_eq!(from_doc.signature.returned_callable_params.len(), 2);
        assert_eq!(from_doc.signature.returned_callable_params[0].name, "item");
        assert_eq!(from_doc.signature.returned_callable_params[0].param_type, "App\\Model\\Item");
        assert_eq!(from_doc.signature.returned_callable_params[1].name, "p1");
        assert_eq!(from_doc.signature.returned_callable_params[1].param_type, "int");

        let top_fn = doc.targets.iter().find(|t| t.id == "Functional\\top_factory").unwrap();
        assert_eq!(top_fn.signature.returned_callable_params.len(), 1);
        assert_eq!(top_fn.signature.returned_callable_params[0].name, "s");
        assert!(top_fn.signature.returned_callable_params[0].constraints.contains(&"length == 4".to_string()));
    }

    #[test]
    fn test_php_callback_return_inference_and_structural_string_samples() {
        let code = r#"<?php
namespace Pipeline;

use App\Dto\Result;

class Transformer
{
    /**
     * @param callable(int): Result $mapper
     * @param ?\Closure(string): int $scorer
     */
    public function run(
        callable $mapper,
        ?\Closure $scorer,
        callable $pred,
        callable $formatter,
        $listGen,
        string $kvPairs,
        string $bracedCsv,
        string $singleDelim,
        string $affixed,
    ): void {
        if (!$pred(1)) {
            return;
        }
        $len = strlen($formatter('hi'));
        foreach ($listGen() as $row) {
            $n = count($listGen());
        }
        $rows = explode(';', $kvPairs);
        if (str_contains($kvPairs, '=')) {
            $ok = true;
        }
        if (str_contains($bracedCsv, '{') && str_contains($bracedCsv, '}')) {
            $parts = explode(',', $bracedCsv);
        }
        $segs = explode(':', $singleDelim);
        if (str_starts_with($affixed, 'pre_') && str_ends_with($affixed, '.json') && strpos($affixed, '/') !== false) {
            $ok = false;
        }
    }
}
"#;
        let doc = PhpExtractor::extract_source("src/Transformer.php", code).unwrap();
        let run = doc.targets.iter().find(|t| t.id == "Pipeline\\Transformer::run").unwrap();
        let params = &run.signature.parameters;

        assert!(params[0].constraints.contains(&"cb_return:App\\Dto\\Result".to_string()));
        assert!(params[1].constraints.contains(&"cb_return:int".to_string()));
        assert!(params[2].constraints.contains(&"cb_return:bool".to_string()));
        assert!(params[3].constraints.contains(&"cb_return:string".to_string()));
        assert!(params[4].constraints.contains(&"cb_return:array".to_string()));

        assert!(params[5].constraints.contains(&"struct_sample:a=1;b=2".to_string()));
        assert!(params[6].constraints.contains(&"struct_sample:{a,b}".to_string()));
        assert!(params[7].constraints.contains(&"struct_sample:a:b".to_string()));
        assert!(params[8].constraints.contains(&"struct_sample:pre_a/b.json".to_string()));
    }

    #[test]
    fn test_php_type_guard_and_nullable_guard_constraints() {
        let code = r#"<?php
namespace Guards;

use App\Dto\Item;

class Inspector
{
    public function inspect(mixed $val, mixed $opt): string
    {
        if (is_array($val)) {
            return 'arr';
        }
        if ($val instanceof Item) {
            return 'item';
        }
        if ($val === null || isset($opt)) {
            return $opt ?? 'none';
        }
        if (is_callable($opt)) {
            return 'cb';
        }
        return 'other';
    }
}
"#;
        let doc = PhpExtractor::extract_source("src/Inspector.php", code).unwrap();
        let t = doc.targets.iter().find(|t| t.id == "Guards\\Inspector::inspect").unwrap();
        let val_cs = &t.signature.parameters[0].constraints;
        assert!(val_cs.contains(&"type_guard:array".to_string()));
        assert!(val_cs.contains(&"instanceof:App\\Dto\\Item".to_string()));
        assert!(val_cs.contains(&"nullable_guard".to_string()));

        let opt_cs = &t.signature.parameters[1].constraints;
        assert!(opt_cs.contains(&"type_guard:callable".to_string()));
        assert!(opt_cs.contains(&"nullable_guard".to_string()));
    }

    #[test]
    fn test_find_inline_branch_lines_detects_compound_and_ignores_plain_multiline_if() {
        let code = r#"<?php
class Demo {
    public function plain(int $x): int {
        if ($x > 0) {
            return 1;
        }
        return 0;
    }

    public function inlineBranches(int $a, ?int $b): int {
        $ok = $a > 0 && $b !== null;
        $t = $ok ? 1 : 2;
        $c = $b ?? 0;
        $b ??= 5;
        if ($a === 9) { return 9; }
        return match ($c) {
            0 => $t,
            default => $b,
        };
    }
}
"#;
        let lines = PhpExtractor::find_inline_branch_lines(code);
        assert!(!lines.contains(&4) && !lines.contains(&5) && !lines.contains(&6), "plain multiline if must not be flagged: {:?}", lines);
        assert!(lines.contains(&11), "&& line 11 expected: {:?}", lines);
        assert!(lines.contains(&12), "?: line 12 expected: {:?}", lines);
        assert!(lines.contains(&13), "?? line 13 expected: {:?}", lines);
        assert!(lines.contains(&14), "??= line 14 expected: {:?}", lines);
        assert!(lines.contains(&15), "single-line if line 15 expected: {:?}", lines);
        assert!(lines.contains(&16), "match line 16 expected: {:?}", lines);
    }

    #[test]
    fn test_php_exit_and_die_set_process_isolation() {
        let code = r#"<?php
namespace App\Http;

class ExitingController {
    private function halt(): void {
        die('stop');
    }
    public function show(): void {
        exit(0);
    }
    public function viaHelper(): void {
        $this->halt();
    }
    public function safe(): int {
        return 42;
    }
}

class GuardedInCtor {
    public function __construct() {
        $this->deny();
    }
    private function deny(): void {
        exit;
    }
    public function index(): string {
        return 'ok';
    }
    public static function ping(): string {
        return 'pong';
    }
}

function exitFn(): void {
    exit(1);
}
"#;
        let doc = PhpExtractor::extract_source("app/controller/Test.php", code).unwrap();
        let show = doc.targets.iter().find(|t| t.id == "App\\Http\\ExitingController::show").unwrap();
        assert!(show.process_isolation, "direct exit must set process_isolation");
        let via_helper = doc.targets.iter().find(|t| t.id == "App\\Http\\ExitingController::viaHelper").unwrap();
        assert!(via_helper.process_isolation, "helper die() must propagate process_isolation");
        let safe = doc.targets.iter().find(|t| t.id == "App\\Http\\ExitingController::safe").unwrap();
        assert!(!safe.process_isolation, "safe method must not set process_isolation");

        let index = doc.targets.iter().find(|t| t.id == "App\\Http\\GuardedInCtor::index").unwrap();
        assert!(index.process_isolation, "ctor helper exit must propagate to instance methods");
        let ping = doc.targets.iter().find(|t| t.id == "App\\Http\\GuardedInCtor::ping").unwrap();
        assert!(!ping.process_isolation, "static method without ctor need not be isolated");

        let func = doc.targets.iter().find(|t| t.id == "App\\Http\\exitFn").unwrap();
        assert!(func.process_isolation, "standalone function exit must set process_isolation");
    }
}
