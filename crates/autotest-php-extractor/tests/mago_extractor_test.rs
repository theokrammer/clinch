use std::path::Path;

use autotest_core::project_index::ProjectIndex;
use autotest_php_extractor::PhpExtractor;

#[test]
fn test_mago_grouped_aliased_use_and_dnf_types() {
    let src = r#"<?php
namespace App\Service;

use App\Model\{Item, Order as OrdAlias};
use Countable;
use Iterator;

class Handler {
    public function handle((Countable&Iterator)|null $items, OrdAlias $order): Item {
        if ($order instanceof self) {
            return new Item();
        }
        return new Item();
    }
}
"#;
    let classes = PhpExtractor::parse_php(src).expect("should parse grouped use + DNF");
    assert_eq!(classes.len(), 1);
    let m = classes[0].methods.iter().find(|m| m.name == "handle").unwrap();
    assert_eq!(m.parameters[0].param_type, "(Countable&Iterator)|null");
    assert_eq!(m.parameters[1].param_type, "App\\Model\\Order");
    assert!(
        m.parameters[1]
            .constraints
            .iter()
            .any(|c| c == "instanceof:App\\Service\\Handler"),
        "instanceof self should resolve to enclosing FQCN, got {:?}",
        m.parameters[1].constraints
    );
    assert_eq!(m.return_type.as_deref(), Some("App\\Model\\Item"));
}

#[test]
fn test_mago_closure_shadowing_and_local_aliases() {
    let src = r#"<?php
class Scoped {
    public function check(string $mode, int $count): string {
        $alias = $mode;
        if ($alias === 'fast') {
            return 'ok';
        }
        $fn = function (string $mode) use ($count) {
            if ($mode === 'shadowed_inner' || $count > 10) {
                return 1;
            }
            return 0;
        };
        return (string) $fn('shadowed_inner');
    }
}
"#;
    let classes = PhpExtractor::parse_php(src).expect("should parse");
    let m = classes[0].methods.iter().find(|m| m.name == "check").unwrap();
    let mode_c = &m.parameters[0].constraints;
    let count_c = &m.parameters[1].constraints;
    assert!(mode_c.contains(&"eq:fast".to_string()), "{:?}", mode_c);
    assert!(
        !mode_c.contains(&"eq:shadowed_inner".to_string()),
        "closure parameter $mode must shadow outer $mode: {:?}",
        mode_c
    );
    assert!(
        count_c.contains(&"cmp:>:10".to_string()),
        "captured $count in use(...) should propagate: {:?}",
        count_c
    );
}

#[test]
fn test_mago_ast_metadata_and_defines() {
    let iface_src = r#"<?php
namespace App\Contracts;
use App\Dto\User;
interface UserRepo {
    public function find(int $id): ?User;
}
"#;
    let enum_src = r#"<?php
namespace App\Enum;
enum Role: string {
    case Admin = 'admin';
    case Guest = 'guest';
}
"#;
    let boot_src = r#"<?php
if (!defined('APP_NAME')) {
    define('APP_NAME', 'Autotest' . '_PHP');
}
define('PORT_MAP', ['http' => 80, 'https' => 443]);
"#;
    let mut index = ProjectIndex::new();
    PhpExtractor::index_project_metadata(&mut index, None, "src/Contracts/UserRepo.php", iface_src);
    PhpExtractor::index_project_metadata(&mut index, None, "src/Enum/Role.php", enum_src);
    PhpExtractor::harvest_defines(&mut index, boot_src, Some(Path::new("/tmp/project")));

    assert_eq!(
        index.resolve_method_return_type("App\\Contracts\\UserRepo", "find"),
        Some("App\\Dto\\User|null")
    );
    let cases = index.enum_cases.get("App\\Enum\\Role").expect("enum cases");
    assert_eq!(cases.len(), 2);
    assert!(cases[0].is_php_enum);
    assert_eq!(cases[0].value, Some(serde_json::json!("admin")));
    assert_eq!(
        index.constant_defaults.get("APP_NAME"),
        Some(&serde_json::json!("Autotest_PHP"))
    );
    assert_eq!(
        index.constant_defaults.get("PORT_MAP"),
        Some(&serde_json::json!({"http": 80, "https": 443}))
    );
}

#[test]
fn test_mago_analyzer_enriches_untyped_returns_and_respects_toggle() {
    let src = r#"<?php
namespace App\Calc;

class TaxHelper {
    public function label(int $code) {
        if ($code > 0) {
            return 'positive';
        }
        return 'zero_or_negative';
    }
}
"#;
    unsafe { std::env::remove_var("AUTOTEST_PHP_ANALYZER") };
    let doc_on = PhpExtractor::extract_source("src/Calc/TaxHelper.php", src).unwrap();
    let m_on = &doc_on.targets[0];
    assert_eq!(m_on.signature.return_type.as_deref(), Some("string"));

    unsafe { std::env::set_var("AUTOTEST_PHP_ANALYZER", "0") };
    let doc_off = PhpExtractor::extract_source("src/Calc/TaxHelper.php", src).unwrap();
    unsafe { std::env::remove_var("AUTOTEST_PHP_ANALYZER") };
    let m_off = &doc_off.targets[0];
    assert_eq!(m_off.signature.return_type, None);
}

#[test]
fn test_mago_review_fixes_static_factories_dnf_docblock_and_mixed_param() {
    let src = r#"<?php
namespace App\Money;

class Amount {
    private function __construct(public string $raw) {}

    public static function maybe(string $s): ?self {
        return $s === '' ? null : new self($s);
    }

    /**
     * @param (Countable&Iterator)|null $items
     */
    public static function parse(string $s, mixed $extra = null, $items = null): self {
        if ($s === 'zero') {
            return new self('0');
        }
        if ($extra === null) {
            return new self($s);
        }
        return new self($s . (string) $extra);
    }

    public function value(): string {
        return $this->raw;
    }
}
"#;
    let doc = PhpExtractor::extract_source("src/Money/Amount.php", src).unwrap();
    let val = doc.targets.iter().find(|t| t.id == "App\\Money\\Amount::value").unwrap();

    // Non-nullable `parse` should be preferred over nullable `maybe`, and carry body constraints (`eq:zero`).
    assert_eq!(val.signature.static_factories.len(), 1, "{:?}", val.signature.static_factories);
    assert_eq!(val.signature.static_factories[0].name, "parse");
    assert!(
        val.signature.static_factories[0].parameters[0]
            .constraints
            .contains(&"eq:zero".to_string()),
        "static factory params should retain body constraints: {:?}",
        val.signature.static_factories[0].parameters[0].constraints
    );

    // `mixed` parameter must remain `mixed` even with mago-analyzer enabled.
    let parse_t = doc.targets.iter().find(|t| t.id == "App\\Money\\Amount::parse").unwrap();
    assert_eq!(parse_t.signature.parameters[1].param_type, "mixed");
    assert_eq!(parse_t.signature.parameters[2].param_type, "(Countable&Iterator)|null");
}

#[test]
fn test_mago_batch3_4_regression_fixes() {
    let src = r#"<?php
namespace App\Spec;

/**
 * @psalm-type InputMap = array{a: string}
 */
class Codec {
    private const INNER = '[a-z]{2}';
    private const REGEX = '/^urn:' . self::INNER . '$/x # comment';
    private const ALLOWED = ['nfc', 'nfd'];

    /** @param InputMap $components */
    public function __construct(
        private string $nid,
        array $components = [],
    ) {
        if ($nid === '') {
            throw new \InvalidArgumentException('empty nid');
        }
    }

    public static function uuid1(): string {
        return 'time-based-uuid';
    }

    public static function create(mixed $urn, mixed $cfg, int $mult): string {
        if (0 > $mult) {
            throw new \InvalidArgumentException('neg');
        }
        $a = $cfg['alpha'] ?? 'default';
        $b = $cfg['beta'];
        $urn = match (true) {
            is_string($urn) => $urn,
            default => (string) $urn,
        };
        if (1 === preg_match(self::REGEX, $urn)) {
            return Currency::of((string) $urn);
        }
        if (0 <= $mult && 10 >= $mult) {
            return $this->provider->lookup($urn);
        }
        return in_array($urn, self::ALLOWED, true) ? $a : $b;
    }

    public function format(string|\BackedEnum $val): string {
        if ($val instanceof \BackedEnum) {
            return (string) $val->value;
        }
        return $val;
    }
}
"#;
    let doc = PhpExtractor::extract_source("src/Spec/Codec.php", src).unwrap();

    // 1. uuid1 detected as rng
    let uuid1 = doc.targets.iter().find(|t| t.id == "App\\Spec\\Codec::uuid1").unwrap();
    assert!(
        uuid1.detected_side_effects.iter().any(|e| e.effect_type == "rng"),
        "uuid1 should be marked rng: {:?}",
        uuid1.detected_side_effects
    );

    // 2. Constructor body constraints retained on constructor_args & InputMap alias does not clobber array
    let fmt = doc.targets.iter().find(|t| t.id == "App\\Spec\\Codec::format").unwrap();
    assert!(
        fmt.signature.constructor_args[0].constraints.contains(&"non-empty-string".to_string()),
        "ctor $nid constraint should be preserved: {:?}",
        fmt.signature.constructor_args[0].constraints
    );
    assert_eq!(fmt.signature.constructor_args[1].param_type, "array");

    // 3. $val->value on string|\BackedEnum must NOT emit prop:value
    assert!(
        !fmt.signature.parameters[0].constraints.iter().any(|c| c == "prop:value"),
        "typed string|BackedEnum must not gain prop:value: {:?}",
        fmt.signature.parameters[0].constraints
    );

    // 4. create(): same-scope reassignment keeps regex, Yoda throw inversion, Yoda compound, forward:, prop:, prop_nullish:
    let cr = doc.targets.iter().find(|t| t.id == "App\\Spec\\Codec::create").unwrap();
    let urn_cs = &cr.signature.parameters[0].constraints;
    let cfg_cs = &cr.signature.parameters[1].constraints;
    let mult_cs = &cr.signature.parameters[2].constraints;

    assert!(urn_cs.iter().any(|c| c.starts_with("regex:")), "reassigned $urn should keep regex: {:?}", urn_cs);
    assert!(urn_cs.iter().any(|c| c == "forward:Currency::of:0"), "casted static forward missing: {:?}", urn_cs);
    assert!(urn_cs.iter().any(|c| c == "forward:lookup:0"), "instance method forward missing: {:?}", urn_cs);
    assert!(urn_cs.iter().any(|c| c == "lookup_key:ALLOWED"), "in_array self::CONST missing: {:?}", urn_cs);

    assert!(cfg_cs.contains(&"prop:beta".to_string()), "array access prop: missing: {:?}", cfg_cs);
    assert!(cfg_cs.contains(&"prop_nullish:alpha".to_string()), "?? prop_nullish: missing: {:?}", cfg_cs);

    assert!(mult_cs.contains(&">= 0".to_string()), "Yoda throw guard `0 > $mult` failed to invert: {:?}", mult_cs);
    assert!(
        cr.relational_constraints.iter().any(|r| r == "compound:mult >= 0&&mult <= 10"),
        "Yoda compound failed: {:?}",
        cr.relational_constraints
    );
}

#[test]
fn test_mago_dynamic_preg_concat_and_ternary_calls() {
    let src = r#"<?php
namespace App\Str;

class Matcher {
    public function replaceMatches(string $fromRegexp, string $subject, bool $cb): string {
        $replace = $cb ? 'preg_replace_callback' : 'preg_replace';
        return (string) $replace($fromRegexp . 'u', static fn($m) => '', $subject);
    }

    public function split(string $delimiter, string $value): array {
        return preg_split($delimiter, $value);
    }
}
"#;
    let doc = PhpExtractor::extract_source("src/Str/Matcher.php", src).unwrap();
    let rep = doc.targets.iter().find(|t| t.id == "App\\Str\\Matcher::replaceMatches").unwrap();
    assert!(
        rep.signature.parameters[0].constraints.contains(&"struct_sample:/test/".to_string()),
        "dynamic ternary preg_replace + concat should emit struct_sample:/test/: {:?}",
        rep.signature.parameters[0].constraints
    );
    let spl = doc.targets.iter().find(|t| t.id == "App\\Str\\Matcher::split").unwrap();
    assert!(
        spl.signature.parameters[0].constraints.contains(&"struct_sample:/test/".to_string()),
        "preg_split delimiter param should emit struct_sample:/test/: {:?}",
        spl.signature.parameters[0].constraints
    );
}

