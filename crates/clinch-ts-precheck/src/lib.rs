use std::collections::BTreeMap;

use clinch_core::{
    DetectedSideEffect, FactorySignature, MockCallHint, ParameterDefinition, ProjectIndex,
    ScenarioDocument, SignatureDefinition, SourceMetadata, TargetDefinition, TargetKind,
};
use sha2::{Digest, Sha256};
use thiserror::Error;

pub mod ast_extract;
pub mod metadata;
pub mod oxc_parse;
pub mod semantic_constraints;

#[derive(Error, Debug)]
pub enum TsExtractorError {
    #[error("Parse error: {0}")]
    ParseError(String),
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone)]
pub struct TsClassMetadata {
    pub class_name: String,
    pub is_exported: bool,
    pub is_abstract: bool,
    pub implements: Vec<String>,
    pub private_constructor: bool,
    pub constructor_params: Vec<ParameterDefinition>,
    pub static_factories: Vec<FactorySignature>,
    pub public_properties: Vec<String>,
    pub private_properties: Vec<String>,
    pub methods: Vec<TsMethodMetadata>,
    pub requires_fallback: bool,
}

#[derive(Debug, Clone)]
pub struct TsMethodMetadata {
    pub name: String,
    pub is_static: bool,
    pub is_public: bool,
    pub is_async: bool,
    pub parameters: Vec<ParameterDefinition>,
    pub return_type: Option<String>,
    pub returned_callable_params: Vec<ParameterDefinition>,
    pub detected_side_effects: Vec<DetectedSideEffect>,
    pub metadata_keys: Vec<String>,
    pub throws: Vec<String>,
    pub relational_constraints: Vec<String>,
    pub sequential_mock_targets: Vec<String>,
    pub has_catch_block: bool,
    pub emitted_events: Vec<String>,
    pub ctor_constraints: BTreeMap<String, Vec<String>>,
    pub reads_props: Vec<String>,
    pub writes_props: Vec<String>,
    pub mock_call_hints: Vec<MockCallHint>,
    pub line_range: Option<[usize; 2]>,
    pub required_env_vars: Vec<String>,
    pub called_this_methods: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct TsFunctionMetadata {
    pub name: String,
    pub is_exported: bool,
    pub is_async: bool,
    pub parameters: Vec<ParameterDefinition>,
    pub return_type: Option<String>,
    pub returned_callable_params: Vec<ParameterDefinition>,
    pub detected_side_effects: Vec<DetectedSideEffect>,
    pub metadata_keys: Vec<String>,
    pub throws: Vec<String>,
    pub relational_constraints: Vec<String>,
    pub sequential_mock_targets: Vec<String>,
    pub has_catch_block: bool,
    pub emitted_events: Vec<String>,
    pub mock_call_hints: Vec<MockCallHint>,
    pub line_range: Option<[usize; 2]>,
    pub required_env_vars: Vec<String>,
    pub called_this_methods: Vec<String>,
}

pub struct TsPrecheckExtractor;

impl TsPrecheckExtractor {
    pub fn extract_source(file_path: &str, content: &str) -> Result<ScenarioDocument, TsExtractorError> {
        let extracted = ast_extract::extract_program(Some(file_path), content)?;
        let (impl_hash, _public_contract_hash) = Self::compute_hashes(
            content,
            &extracted.classes,
            &extracted.interfaces,
            &extracted.functions,
        );

        let mut targets = Vec::new();
        let mut dependencies = BTreeMap::new();

        for class in &extracted.classes {
            if !class.is_exported {
                continue;
            }

            for method in &class.methods {
                if !method.is_public || method.name.starts_with('_') {
                    continue;
                }

                let target_id = format!("{}.{}", class.class_name, method.name);
                let kind = if method.is_static {
                    TargetKind::Function
                } else {
                    TargetKind::Method
                };

                for dep in &class.constructor_params {
                    let type_name = dep.param_type.trim();
                    if !type_name.is_empty()
                        && !["string", "number", "boolean", "any", "unknown", "object"]
                            .contains(&type_name)
                    {
                        dependencies.insert(
                            type_name.to_string(),
                            "contract_sha256:discovered".to_string(),
                        );
                    }
                }

                let mut ctor_args_for_target = class.constructor_params.clone();
                for ctor_p in &mut ctor_args_for_target {
                    if let Some(extra) = method.ctor_constraints.get(&ctor_p.name) {
                        for c in extra {
                            if !ctor_p.constraints.contains(c) {
                                ctor_p.constraints.push(c.clone());
                            }
                        }
                    }
                }

                targets.push(TargetDefinition {
                    id: target_id,
                    kind,
                    signature: SignatureDefinition {
                        constructor_args: ctor_args_for_target,
                        parameters: method.parameters.clone(),
                        return_type: method.return_type.clone(),
                        static_factories: class.static_factories.clone(),
                        implements: class.implements.clone(),
                        private_constructor: class.private_constructor,
                        is_abstract: class.is_abstract,
                        returned_callable_params: method.returned_callable_params.clone(),
                    },
                    detected_side_effects: method.detected_side_effects.clone(),
                    metadata_keys: method.metadata_keys.clone(),
                    relational_constraints: method.relational_constraints.clone(),
                    sequential_mock_targets: method.sequential_mock_targets.clone(),
                    has_catch_block: method.has_catch_block,
                    emitted_events: method.emitted_events.clone(),
                    reads_props: method.reads_props.clone(),
                    writes_props: method.writes_props.clone(),
                    mock_call_hints: method.mock_call_hints.clone(),
                    line_range: method.line_range,
                    required_env_vars: method.required_env_vars.clone(),
                    required_constants: Vec::new(),
                    process_isolation: false,
                    scenarios: Vec::new(),
                });
            }
        }

        for func in &extracted.functions {
            if !func.is_exported {
                continue;
            }

            targets.push(TargetDefinition {
                id: func.name.clone(),
                kind: TargetKind::Function,
                signature: SignatureDefinition {
                    constructor_args: Vec::new(),
                    parameters: func.parameters.clone(),
                    return_type: func.return_type.clone(),
                    static_factories: Vec::new(),
                    implements: Vec::new(),
                    private_constructor: false,
                    is_abstract: false,
                    returned_callable_params: func.returned_callable_params.clone(),
                },
                detected_side_effects: func.detected_side_effects.clone(),
                metadata_keys: func.metadata_keys.clone(),
                relational_constraints: func.relational_constraints.clone(),
                sequential_mock_targets: func.sequential_mock_targets.clone(),
                has_catch_block: func.has_catch_block,
                emitted_events: func.emitted_events.clone(),
                reads_props: Vec::new(),
                writes_props: Vec::new(),
                mock_call_hints: func.mock_call_hints.clone(),
                line_range: func.line_range,
                required_env_vars: func.required_env_vars.clone(),
                required_constants: Vec::new(),
                process_isolation: false,
                scenarios: Vec::new(),
            });
        }

        let analyzer_name = if extracted.classes.iter().any(|c| c.requires_fallback) {
            "oxc-parser+oxc-semantic+fallback@0.160.0"
        } else {
            "oxc-parser+oxc-semantic@0.160.0"
        };

        if extracted.non_node_global {
            for target in &mut targets {
                if !target
                    .detected_side_effects
                    .iter()
                    .any(|e| e.target == "runtime.non_node_global")
                {
                    target.detected_side_effects.push(DetectedSideEffect {
                        effect_type: "unmockable_side_effect".to_string(),
                        target: "runtime.non_node_global".to_string(),
                        mockable: false,
                    });
                }
            }
        }

        Ok(ScenarioDocument {
            schema: Some(clinch_core::SCENARIO_SCHEMA_URL.to_string()),
            schema_version: "1.0".to_string(),
            source: SourceMetadata {
                file: file_path.to_string(),
                content_hash: impl_hash,
                analyzer: analyzer_name.to_string(),
                dependencies,
            },
            fixtures: BTreeMap::new(),
            targets,
        })
    }

    pub fn index_project_metadata(index: &mut ProjectIndex, source_file: &str, content: &str) {
        metadata::index_ts_project_metadata(index, source_file, content);
    }

    pub fn compute_hashes(
        content: &str,
        classes: &[TsClassMetadata],
        interfaces: &[String],
        functions: &[TsFunctionMetadata],
    ) -> (String, String) {
        let mut hasher_impl = Sha256::new();
        hasher_impl.update(content.as_bytes());
        let impl_hash = format!("sha256:{:x}", hasher_impl.finalize());

        let mut hasher_contract = Sha256::new();
        for iface in interfaces {
            hasher_contract.update(iface.as_bytes());
            hasher_contract.update(b";");
        }

        for class in classes {
            if !class.is_exported {
                continue;
            }
            hasher_contract.update(class.class_name.as_bytes());
            for ctor_p in &class.constructor_params {
                hasher_contract.update(ctor_p.name.as_bytes());
                hasher_contract.update(ctor_p.param_type.as_bytes());
            }
            for prop in &class.public_properties {
                hasher_contract.update(prop.as_bytes());
            }
            for method in &class.methods {
                if method.is_public {
                    hasher_contract.update(method.name.as_bytes());
                    for p in &method.parameters {
                        hasher_contract.update(p.name.as_bytes());
                        hasher_contract.update(p.param_type.as_bytes());
                    }
                    if let Some(ret) = &method.return_type {
                        hasher_contract.update(ret.as_bytes());
                    }
                }
            }
        }

        for func in functions {
            if !func.is_exported && !classes.is_empty() {
                continue;
            }
            hasher_contract.update(func.name.as_bytes());
            for p in &func.parameters {
                hasher_contract.update(p.name.as_bytes());
                hasher_contract.update(p.param_type.as_bytes());
            }
            if let Some(ret) = &func.return_type {
                hasher_contract.update(ret.as_bytes());
            }
        }

        let public_contract_hash = format!("sha256:{:x}", hasher_contract.finalize());
        (impl_hash, public_contract_hash)
    }

    pub fn parse_typescript(
        source: &str,
    ) -> Result<(Vec<TsClassMetadata>, Vec<String>, Vec<TsFunctionMetadata>), TsExtractorError> {
        let extracted = ast_extract::extract_program(None, source)?;
        Ok((extracted.classes, extracted.interfaces, extracted.functions))
    }

    pub fn strip_comments(source: &str) -> String {
        oxc_parse::strip_comments_ast(source)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_ts_arrow_fields_generic_arrows_export_alias_and_line_ranges() {
        let src = "/* c\n c */\nexport class Hono {\n  fire = (): void => {\n    go()\n  }\n  run(a: string): string {\n    if (a.includes('\\\\')) { throw new Error('x') }\n    return a\n  }\n}\nexport const compose = <E extends Env = Env>(\n  mw: Array<(c: E) => void>,\n): ((c: E) => Promise<void>) => {\n  return async (c) => {}\n}\nexport { Hono as HonoBase }\n";
        let (classes, _i, functions) = TsPrecheckExtractor::parse_typescript(src).unwrap();
        let c = &classes[0];
        assert_eq!(c.class_name, "HonoBase");
        assert!(c.is_exported);
        let fire = c.methods.iter().find(|m| m.name == "fire").expect("fire");
        assert_eq!(fire.line_range, Some([4, 6]));
        let run = c.methods.iter().find(|m| m.name == "run").expect("run");
        assert_eq!(run.line_range, Some([7, 10]));
        assert!(!run.parameters[0].constraints.iter().any(|x| x.contains("\\\\")), "{:?}", run.parameters[0].constraints);
        let compose = functions.iter().find(|f| f.name == "compose").expect("compose");
        assert!(compose.is_exported);
        assert_eq!(compose.line_range.unwrap()[0], 12);
    }

    #[test]
    fn test_ts_typed_exported_arrow_functions() {
        let src = r#"
export const rssRequestHandler: any = async (request: IRequest, moduleOpts: RssFeedModuleOptions) => {
  return request.url;
};
export const rssFeedPluginBnn: FastifyPluginCallback<RssFeedModuleOptions> = async (
  fastify,
  _opts,
  done,
) => {
  done();
};
export const typedFn: (a: string) => number = (x) => {
  return x.length;
};
"#;
        let (_c, _i, functions) = TsPrecheckExtractor::parse_typescript(src).unwrap();
        for expected in ["rssRequestHandler", "rssFeedPluginBnn", "typedFn"] {
            let f = functions.iter().find(|f| f.name == expected).expect(expected);
            assert!(f.is_exported, "{}", expected);
        }
        assert_eq!(
            functions.iter().find(|f| f.name == "rssRequestHandler").unwrap().parameters.len(),
            2
        );
    }

    #[test]
    fn test_ts_extracts_required_env_vars_top_level_and_branches() {
        let src = r#"
import { env } from "inaf:env";
const APP_REVIEW_ENABLED = env("INAF_PAYWALL_APP_REVIEW_ENABLED")?.toLowerCase() === "true";
export function check(x: string): boolean {
  if (!APP_REVIEW_ENABLED) return false;
  return process.env.NODE_ENV === "production" || process.env["MODE"] === "strict";
}
"#;
        let doc = TsPrecheckExtractor::extract_source("lambdas/check.ts", src).unwrap();
        let t = &doc.targets[0];
        assert!(t.required_env_vars.contains(&"INAF_PAYWALL_APP_REVIEW_ENABLED".to_string()), "{:?}", t.required_env_vars);
        assert!(t.required_env_vars.contains(&"INAF_PAYWALL_APP_REVIEW_ENABLED=true".to_string()), "{:?}", t.required_env_vars);
        assert!(t.required_env_vars.contains(&"MODE=strict".to_string()), "{:?}", t.required_env_vars);
    }

    #[test]
    fn test_ts_top_level_non_node_global_side_effect() {
        let deno_top = "const { open } = Deno;\nexport const serveStatic = <E extends Env = Env>(o: E) => { return o; };\n";
        let doc_top = TsPrecheckExtractor::extract_source("src/adapter/deno/serve-static.ts", deno_top).unwrap();
        assert!(doc_top.targets[0]
            .detected_side_effects
            .iter()
            .any(|e| !e.mockable && e.target == "runtime.non_node_global"));

        let deno_fn = "export const upgrade = () => {\n  return Deno.upgradeWebSocket();\n};\n";
        let doc_fn = TsPrecheckExtractor::extract_source("src/adapter/deno/ws.ts", deno_fn).unwrap();
        assert!(!doc_fn.targets[0]
            .detected_side_effects
            .iter()
            .any(|e| e.target == "runtime.non_node_global"));
    }

    #[test]
    fn test_ts_class_extraction_with_parameter_properties() {
        let code = r#"
            export class OrderService {
                #privateKey: string;
                public status: string;

                constructor(
                    public readonly paymentGateway: IPaymentGateway,
                    private maxRetries: number,
                    public currency: string = "EUR"
                ) {
                    this.#privateKey = "secret";
                    this.status = "INIT";
                }

                public static create(gateway: IPaymentGateway): OrderService {
                    return new OrderService(gateway, 3, "EUR");
                }

                public async processOrder(orderId: string, amount: number): Promise<boolean> {
                    if (amount <= 0) {
                        throw new InvalidAmountError("Amount must be positive");
                    }
                    const res = await this.paymentGateway.charge(orderId, amount);
                    return res.success;
                }

                private internalHelper(): void {}
            }
        "#;

        let doc = TsPrecheckExtractor::extract_source("src/order.ts", code).unwrap();
        assert_eq!(doc.targets.len(), 2);

        let process_target = doc.targets.iter().find(|t| t.id == "OrderService.processOrder").unwrap();
        assert_eq!(process_target.kind, TargetKind::Method);
        assert_eq!(process_target.signature.parameters.len(), 2);

        let ctor = &process_target.signature.constructor_args;
        assert_eq!(ctor.len(), 3);
        assert_eq!(ctor[0].name, "paymentGateway");
        assert_eq!(ctor[0].param_type, "IPaymentGateway");

        assert!(doc.source.dependencies.contains_key("IPaymentGateway"));
    }

    #[test]
    fn test_unmockable_side_effect_detection() {
        let code = r#"
            export class FatalWorker {
                public run(action: string): void {
                    if (action === "die") {
                        process.exit(1);
                    }
                    eval("console.log('danger')");
                }
            }
        "#;

        let doc = TsPrecheckExtractor::extract_source("src/fatal.ts", code).unwrap();
        let target = &doc.targets[0];
        let unmockable = target.detected_side_effects.iter().filter(|e| !e.mockable).count();
        assert_eq!(unmockable, 2);
    }

    #[test]
    fn test_deterministic_hashes() {
        let code1 = "export class A { public run(): void {} }";
        let code2 = "export class A { public run(): void { const x = 1; } }";

        let make_cls = || TsClassMetadata {
            class_name: "A".to_string(),
            is_exported: true,
            is_abstract: false,
            implements: vec![],
            private_constructor: false,
            constructor_params: vec![],
            static_factories: vec![],
            public_properties: vec![],
            private_properties: vec![],
            methods: vec![TsMethodMetadata {
                name: "run".to_string(),
                is_static: false,
                is_public: true,
                is_async: false,
                parameters: vec![],
                return_type: Some("void".to_string()),
                returned_callable_params: vec![],
                detected_side_effects: vec![],
                metadata_keys: vec![],
                throws: vec![],
                relational_constraints: vec![],
                sequential_mock_targets: vec![],
                has_catch_block: false,
                emitted_events: vec![],
                ctor_constraints: BTreeMap::new(),
                reads_props: vec![],
                writes_props: vec![],
                mock_call_hints: vec![],
                line_range: None,
                required_env_vars: vec![],
                called_this_methods: vec![],
            }],
            requires_fallback: false,
        };

        let (impl1, contract1) = TsPrecheckExtractor::compute_hashes(code1, &[make_cls()], &[], &[]);
        let (impl2, contract2) = TsPrecheckExtractor::compute_hashes(code2, &[make_cls()], &[], &[]);
        assert_ne!(impl1, impl2);
        assert_eq!(contract1, contract2);
    }

    #[test]
    fn test_standalone_functions_extraction() {
        let code = r#"
            export let nanoid = (size: number = 21): string => {
                return "123456789012345678901";
            };

            export function customAlphabet(alphabet: string, defaultSize: number = 21): (size?: number) => string {
                return (size = defaultSize) => alphabet.slice(0, size);
            }
        "#;

        let doc = TsPrecheckExtractor::extract_source("nanoid.ts", code).unwrap();
        assert_eq!(doc.targets.len(), 2);

        let nanoid_target = doc.targets.iter().find(|t| t.id == "nanoid").unwrap();
        assert_eq!(nanoid_target.kind, TargetKind::Function);
        assert_eq!(nanoid_target.signature.parameters.len(), 1);
        assert_eq!(nanoid_target.signature.parameters[0].name, "size");

        let custom_target = doc.targets.iter().find(|t| t.id == "customAlphabet").unwrap();
        assert_eq!(custom_target.kind, TargetKind::Function);
        assert_eq!(custom_target.signature.parameters.len(), 2);
    }

    #[test]
    fn test_nestjs_decorators_and_params() {
        let code = r#"
            @Injectable()
            export class CatsController {
                constructor(
                    @Inject('CAT_SERVICE') private readonly catService: CatService
                ) {}

                @Get(':id')
                public findOne(@Param('id') id: string): Cat {
                    return this.catService.findOne(id);
                }
            }
        "#;

        let doc = TsPrecheckExtractor::extract_source("src/cats.controller.ts", code).unwrap();
        assert_eq!(doc.targets.len(), 1);

        let target = &doc.targets[0];
        assert_eq!(target.id, "CatsController.findOne");
        assert_eq!(target.signature.constructor_args.len(), 1);
        assert_eq!(target.signature.constructor_args[0].name, "catService");
        assert_eq!(target.signature.constructor_args[0].param_type, "CatService");

        assert_eq!(target.signature.parameters.len(), 1);
        assert_eq!(target.signature.parameters[0].name, "id");
        assert_eq!(target.signature.parameters[0].param_type, "string");
    }

    #[test]
    fn test_strip_comments_preserves_urls() {
        let code = r#"
            // Leading comment
            export class ApiClient {
                public readonly url: string = "https://api.example.com/v1"; // trailing comment
                /* block comment */
                public getEndpoint(): string {
                    return 'http://localhost:8080//test';
                }
            }
        "#;
        let stripped = TsPrecheckExtractor::strip_comments(code);
        assert!(stripped.contains("https://api.example.com/v1"));
        assert!(stripped.contains("http://localhost:8080//test"));
        assert!(!stripped.contains("Leading comment"));
        assert!(!stripped.contains("trailing comment"));
        assert!(!stripped.contains("block comment"));
    }

    #[test]
    fn test_generic_params_metadata_keys_and_prop_constraints() {
        let code = r#"
            export class RouteExplorer {
                constructor(private readonly map: Map<string, InstanceWrapper>) {}

                public explore(metadata: RoutePathMetadata, target: Type<any>): string[] {
                    const path = Reflect.getMetadata(PATH_METADATA, target);
                    if (metadata.versioningOptions?.type === 0 && Array.isArray(metadata.modulePath)) {
                        return [metadata.ctrlPath, path];
                    }
                    return [];
                }
            }
        "#;
        let doc = TsPrecheckExtractor::extract_source("src/explorer.ts", code).unwrap();
        let t = &doc.targets[0];
        assert_eq!(t.signature.constructor_args.len(), 1);
        assert_eq!(t.signature.constructor_args[0].param_type, "Map<string, InstanceWrapper>");
        assert!(t.metadata_keys.contains(&"PATH_METADATA".to_string()));
        let meta_param = &t.signature.parameters[0];
        assert!(meta_param.constraints.contains(&"prop:ctrlPath".to_string()));
        assert!(meta_param.constraints.contains(&"prop_arr:modulePath".to_string()));
    }

    #[test]
    fn test_ts_overloads_and_inline_object_param_types() {
        let code = r#"
            export function partial<T extends object>(schema: T): T;
            export function partial<T extends object, M extends { [K in keyof T]?: true }>(schema: T, mask: M): T;
            export function partial(schema: any, mask?: any) {
                return schema;
            }

            export function useContainer(iocContainer: { get(someClass: any): any }, options?: UseContainerOptions): void {
                return;
            }
        "#;
        let doc = TsPrecheckExtractor::extract_source("src/overloads.ts", code).unwrap();
        assert_eq!(doc.targets.len(), 2);
        let partial_targets: Vec<_> = doc.targets.iter().filter(|t| t.id == "partial").collect();
        assert_eq!(partial_targets.len(), 1);
        assert_eq!(partial_targets[0].signature.parameters.len(), 2);

        let uc = doc.targets.iter().find(|t| t.id == "useContainer").unwrap();
        assert_eq!(uc.signature.parameters.len(), 2);
        assert_eq!(uc.signature.parameters[0].name, "iocContainer");
        assert_eq!(uc.signature.parameters[0].param_type, "{ get(someClass: any): any }");
    }

    #[test]
    fn test_ts_static_constraint_mechanisms_length_regex_lookup_and_forwarding() {
        let code = r#"
            const sqlYmdRegex = /(\d{4})-(\d\d)-(\d\d)/;
            const ALGORITHMS = { HS256: "sha256", RS256: "rsa" };

            export function parseSQL(text: string): object {
                if (sqlYmdRegex.exec(text)) {
                    return {};
                }
                return {};
            }

            export function fromSQL(text: string, key: string, alg: string): object {
                if (key.length !== 16) {
                    throw new Error("bad key");
                }
                const found = ALGORITHMS[alg];
                return parseSQL(text);
            }
        "#;
        let doc = TsPrecheckExtractor::extract_source("src/parser.ts", code).unwrap();
        let parse_sql = doc.targets.iter().find(|t| t.id == "parseSQL").unwrap();
        assert!(parse_sql.signature.parameters[0].constraints.contains(&"valid:2024-01-01".to_string()));
        assert!(parse_sql.signature.parameters[0].constraints.contains(&"eq:2024-01-01".to_string()));

        let from_sql = doc.targets.iter().find(|t| t.id == "fromSQL").unwrap();
        assert!(from_sql.signature.parameters[0].constraints.contains(&"forward:parseSQL:0".to_string()));
        assert!(from_sql.signature.parameters[1].constraints.contains(&"length == 16".to_string()));
        assert!(from_sql.signature.parameters[2].constraints.contains(&"lookup_key:ALGORITHMS".to_string()));
    }

    #[test]
    fn test_ts_relational_compound_seams_events_and_sequential_mocks() {
        let code = r#"
            export class Scheduler {
                constructor(private readonly client: HttpClient, private readonly mode: string = 'auto') {}

                public async syncWindow(start: number, end: number, items: string[]): Promise<void> {
                    if (start > 0 && end > 0) {
                        if (start >= end) {
                            throw new Error('invalid range');
                        }
                    }
                    try {
                        for (const item of items) {
                            await this.client.post(item);
                        }
                        const now = Date.now();
                        this.emitter.emit('window.synced', now);
                    } catch (err) {
                        throw err;
                    }
                    if (this.mode === 'strict') {
                        return;
                    }
                }
            }
        "#;
        let doc = TsPrecheckExtractor::extract_source("src/scheduler.ts", code).unwrap();
        let t = &doc.targets[0];
        assert!(t.has_catch_block);
        assert!(t.emitted_events.contains(&"window.synced".to_string()));
        assert!(t.sequential_mock_targets.contains(&"client.post".to_string()));
        assert!(t.relational_constraints.contains(&"rel:start>=end".to_string()));
        assert!(t.relational_constraints.contains(&"compound:start > 0&&end > 0".to_string()));
        assert!(t.signature.parameters[0].constraints.contains(&"cmp:>:0".to_string()));
        assert!(t.signature.parameters[2].constraints.contains(&"loop_iter".to_string()));
        assert!(t.signature.constructor_args[1].constraints.contains(&"eq:strict".to_string()));
        assert!(t.detected_side_effects.iter().any(|e| e.effect_type == "clock_read"));
    }

    #[test]
    fn test_ts_reads_and_writes_props_excludes_deps() {
        let code = r#"
export class Channel {
    private connected = false;
    private queue: string[] = [];
    constructor(private readonly client: TransportClient) {}
    public open(): void {
        this.connected = true;
        this.queue.push("init");
        this.client.connect();
    }
    public send(msg: string): boolean {
        if (!this.connected || this.queue.length === 0) {
            return false;
        }
        return this.client.write(msg);
    }
}
"#;
        let doc = TsPrecheckExtractor::extract_source("src/Channel.ts", code).unwrap();
        let open_t = doc.targets.iter().find(|t| t.id == "Channel.open").unwrap();
        assert!(open_t.writes_props.contains(&"connected".to_string()));
        assert!(open_t.writes_props.contains(&"queue".to_string()));
        assert!(!open_t.writes_props.contains(&"client".to_string()));

        let send_t = doc.targets.iter().find(|t| t.id == "Channel.send").unwrap();
        assert!(send_t.reads_props.contains(&"connected".to_string()));
        assert!(send_t.reads_props.contains(&"queue".to_string()));
        assert!(!send_t.reads_props.contains(&"client".to_string()));
    }

    #[test]
    fn test_ts_nested_compound_arith_fs_read_and_mock_hints() {
        let code = r#"
import * as fs from 'fs';
export class OrderProcessor {
    constructor(private readonly repo: Repo, private readonly logger: Logger) {}

    public handle(a: number, b: number, c: number): boolean {
        if ((a > 0 && b > 0) || c > 10) {
            this.repo.find('A');
            this.repo.find('B');
        }
        if (a + b > c) {
            const raw = fs.readFileSync('config.json', 'utf8');
        }
        const buf: any = {};
        this.repo.fill(buf);
        const ok = buf.loaded;
        this.logger.log('done');
        return Boolean(ok);
    }
}
"#;
        let doc = TsPrecheckExtractor::extract_source("src/order.ts", code).unwrap();
        let t = &doc.targets[0];
        assert!(t.relational_constraints.iter().any(|c| c.starts_with("compound:(a > 0&&b > 0)||c > 10")));
        assert!(t.relational_constraints.iter().any(|c| c.starts_with("arith:") && c.contains("a + b > c")));
        assert!(t.detected_side_effects.iter().any(|e| e.effect_type == "fs_read" && e.target == "fs.read:config.json"));
        assert!(t.mock_call_hints.iter().any(|h| h.target == "repo.find" && h.literal_args == vec![serde_json::json!("A")]));
        assert!(t.mock_call_hints.iter().any(|h| h.target == "repo.find" && h.literal_args == vec![serde_json::json!("B")]));
        assert!(t.mock_call_hints.iter().any(|h| h.target == "logger.log" && h.unconditional));
        assert!(t.mock_call_hints.iter().any(|h| h.target == "repo.fill" && h.mutate_arg_index == Some(0) && h.mutate_prop.as_deref() == Some("loaded")));
    }

    #[test]
    fn test_stage1_constructor_return_inference_and_stage2_abstract_class() {
        let code = r#"
            export abstract class BaseService<T> extends EventBus implements Disposable {
                public abstract execute(id: string): void;
                public buildResult(code: number) {
                    return new ResultBox(code);
                }
            }

            export function createSession(userId: string) {
                if (!userId) {
                    throw new Error("missing");
                }
                return new SessionToken(userId);
            }

            export function explicitRet(): CustomType {
                return new OtherType();
            }
        "#;
        let doc = TsPrecheckExtractor::extract_source("src/base.ts", code).unwrap();
        let build_res = doc.targets.iter().find(|t| t.id == "BaseService.buildResult").unwrap();
        assert!(build_res.signature.is_abstract);
        assert!(build_res.signature.implements.contains(&"EventBus".to_string()));
        assert!(build_res.signature.implements.contains(&"Disposable".to_string()));
        assert_eq!(build_res.signature.return_type.as_deref(), Some("ResultBox"));

        let create_sess = doc.targets.iter().find(|t| t.id == "createSession").unwrap();
        assert!(!create_sess.signature.is_abstract);
        assert_eq!(create_sess.signature.return_type.as_deref(), Some("SessionToken"));

        let explicit = doc.targets.iter().find(|t| t.id == "explicitRet").unwrap();
        assert_eq!(explicit.signature.return_type.as_deref(), Some("CustomType"));
    }

    #[test]
    fn test_stage3b_delete_this_prop_writes() {
        let code = r#"
            export class SessionStore {
                private entries: Record<string, string> = {};
                private activeToken?: string;

                public clear(key: string): void {
                    delete this.entries[key];
                    delete this.activeToken;
                }
            }
        "#;
        let doc = TsPrecheckExtractor::extract_source("src/store.ts", code).unwrap();
        let t = doc.targets.iter().find(|t| t.id == "SessionStore.clear").unwrap();
        assert!(t.writes_props.contains(&"entries".to_string()));
        assert!(t.writes_props.contains(&"activeToken".to_string()));
    }

    #[test]
    fn test_stage4_curried_and_returned_callable_params() {
        let code = r#"
            export const csrf = (opts?: CsrfOptions) => async (c: Context, next: Next) => {
                if (opts?.origin === 'strict') {
                    // checked
                }
                if (c.req.method === 'POST') {
                    return c.text('ok');
                }
                await next();
            };

            export function makeValidator(prefix: string) {
                return async function(payload: Payload, strict: boolean) {
                    if (payload.kind === 'admin' && strict) {
                        return prefix;
                    }
                    return '';
                };
            }

            export function getComparator(): (a: string, b: number) => boolean {
                return externalCompare;
            }
        "#;
        let doc = TsPrecheckExtractor::extract_source("src/middleware.ts", code).unwrap();

        let csrf_t = doc.targets.iter().find(|t| t.id == "csrf").unwrap();
        assert_eq!(csrf_t.signature.parameters[0].name, "opts");
        assert!(csrf_t.signature.parameters[0].constraints.contains(&"prop:origin".to_string()));
        assert_eq!(csrf_t.signature.returned_callable_params.len(), 2);
        assert_eq!(csrf_t.signature.returned_callable_params[0].name, "c");
        assert_eq!(csrf_t.signature.returned_callable_params[0].param_type, "Context");
        assert!(csrf_t.signature.returned_callable_params[0].constraints.contains(&"prop:req".to_string()));
        assert_eq!(csrf_t.signature.returned_callable_params[1].name, "next");
        assert_eq!(csrf_t.signature.returned_callable_params[1].param_type, "Next");

        let val_t = doc.targets.iter().find(|t| t.id == "makeValidator").unwrap();
        assert_eq!(val_t.signature.returned_callable_params.len(), 2);
        assert_eq!(val_t.signature.returned_callable_params[0].name, "payload");
        assert!(val_t.signature.returned_callable_params[0].constraints.contains(&"prop:kind".to_string()));
        assert_eq!(val_t.signature.returned_callable_params[1].param_type, "boolean");

        let cmp_t = doc.targets.iter().find(|t| t.id == "getComparator").unwrap();
        assert_eq!(cmp_t.signature.returned_callable_params.len(), 2);
        assert_eq!(cmp_t.signature.returned_callable_params[0].name, "a");
        assert_eq!(cmp_t.signature.returned_callable_params[0].param_type, "string");
        assert_eq!(cmp_t.signature.returned_callable_params[1].name, "b");
        assert_eq!(cmp_t.signature.returned_callable_params[1].param_type, "number");
    }

    #[test]
    fn test_stage5_cb_return_inference_from_type_and_body() {
        let code = r#"
            export function runTyped(
                pred: (x: string) => boolean,
                loader: (id: number) => Promise<User>,
                noop: (x: string) => Promise<void>,
                opaque: (x: string) => unknown
            ): void {
                if (pred('a')) {
                    loader(1);
                }
                noop('b');
                if (opaque('c').trim().length > 0) {
                    return;
                }
            }

            export function runUntyped(
                check: any,
                fmt: Function,
                calc: unknown,
                gen: any
            ): void {
                if (check(1)) {
                    const s = fmt(2).toUpperCase();
                    const n = calc(3) + 10;
                    for (const item of gen(4)) {
                        console.log(s, n, item);
                    }
                }
            }
        "#;
        let doc = TsPrecheckExtractor::extract_source("src/callbacks.ts", code).unwrap();

        let typed_t = doc.targets.iter().find(|t| t.id == "runTyped").unwrap();
        assert!(typed_t.signature.parameters[0].constraints.contains(&"cb_return:boolean".to_string()));
        assert!(typed_t.signature.parameters[1].constraints.contains(&"cb_return:User".to_string()));
        assert!(!typed_t.signature.parameters[2].constraints.iter().any(|c| c.starts_with("cb_return:")));
        assert!(typed_t.signature.parameters[3].constraints.contains(&"cb_return:string".to_string()));

        let untyped_t = doc.targets.iter().find(|t| t.id == "runUntyped").unwrap();
        assert!(untyped_t.signature.parameters[0].constraints.contains(&"cb_return:boolean".to_string()));
        assert!(untyped_t.signature.parameters[1].constraints.contains(&"cb_return:string".to_string()));
        assert!(untyped_t.signature.parameters[2].constraints.contains(&"cb_return:number".to_string()));
        assert!(untyped_t.signature.parameters[3].constraints.contains(&"cb_return:array".to_string()));
    }

    #[test]
    fn test_stage6_structural_string_samples() {
        let code = r#"
            export function parseCookie(header: string): Record<string, string> {
                const out: Record<string, string> = {};
                if (!header.includes('=')) {
                    return out;
                }
                for (const part of header.split(';')) {
                    const [k, v] = part.split('=');
                    out[k] = v;
                }
                return out;
            }

            export function splitPair(raw: string): string[] {
                return raw.split(':');
            }

            export function parseBracedList(raw: string): string[] {
                if (!raw.startsWith('{') || !raw.endsWith('}')) {
                    return [];
                }
                return raw.split(',');
            }

            export function ignoreCustomMethod(item: any): void {
                item.foo('bar');
            }
        "#;
        let doc = TsPrecheckExtractor::extract_source("src/strings.ts", code).unwrap();

        let cookie_t = doc.targets.iter().find(|t| t.id == "parseCookie").unwrap();
        assert!(cookie_t.signature.parameters[0].constraints.contains(&"struct_sample:a=1;b=2".to_string()));

        let pair_t = doc.targets.iter().find(|t| t.id == "splitPair").unwrap();
        assert!(pair_t.signature.parameters[0].constraints.contains(&"struct_sample:a:b".to_string()));

        let braced_t = doc.targets.iter().find(|t| t.id == "parseBracedList").unwrap();
        assert!(braced_t.signature.parameters[0].constraints.contains(&"struct_sample:{a,b}".to_string()));

        let ignore_t = doc.targets.iter().find(|t| t.id == "ignoreCustomMethod").unwrap();
        assert!(!ignore_t.signature.parameters[0].constraints.iter().any(|c| c.starts_with("struct_sample:") || c == "prop:foo"));
    }

    #[test]
    fn test_branch_coverage_constraints_prop_bool_nullish_guards_and_nan() {
        let code = r#"
            export function processItem(
                val: unknown,
                opts?: { strict?: boolean; label?: string; count?: number },
                threshold?: number,
            ): string {
                if (typeof val === 'function') {
                    return 'fn';
                }
                if (Array.isArray(val) || val instanceof Date) {
                    return 'arr_or_date';
                }
                if (isNaN(threshold ?? 0)) {
                    return 'nan';
                }
                if (!opts) {
                    return 'empty_opts';
                }
                if (opts?.strict) {
                    return opts.label ?? 'default';
                }
                return opts.label || 'fallback';
            }
        "#;
        let doc = TsPrecheckExtractor::extract_source("src/item.ts", code).unwrap();
        let t = doc.targets.iter().find(|t| t.id == "processItem").unwrap();
        let val_cs = &t.signature.parameters[0].constraints;
        assert!(val_cs.contains(&"type_guard:function".to_string()));
        assert!(val_cs.contains(&"type_guard:array".to_string()));
        assert!(val_cs.contains(&"instanceof:Date".to_string()));

        let opts_cs = &t.signature.parameters[1].constraints;
        assert!(opts_cs.contains(&"nullable_guard".to_string()));
        assert!(opts_cs.contains(&"prop_bool:strict:true".to_string()));
        assert!(opts_cs.contains(&"prop_nullish:label".to_string()));

        let thr_cs = &t.signature.parameters[2].constraints;
        assert!(thr_cs.contains(&"check_nan".to_string()));
        assert!(thr_cs.contains(&"nullable_guard".to_string()));
    }

    #[test]
    fn test_jsdoc_param_types_and_typeof_guard_no_eq_leak() {
        let js = r#"
            export class TimeBox {
                /**
                 * Build from epoch millis.
                 * @param {number} milliseconds - epoch ms
                 * @param {Object} options - options bag
                 * @param {string} [options.zone='local'] - nested option property
                 * @param {string} options.weekSettings - nested option property
                 */
                static fromMillis(milliseconds, options = {}) {
                    if (typeof milliseconds !== 'number') {
                        throw new Error('need number');
                    }
                    return new TimeBox(milliseconds, options);
                }
            }
        "#;
        let doc = TsPrecheckExtractor::extract_source("src/datetime.js", js).unwrap();
        let t = doc.targets.iter().find(|t| t.id == "TimeBox.fromMillis").unwrap();
        assert_eq!(t.signature.parameters[0].param_type, "number");
        assert!(t.signature.parameters[0].constraints.contains(&"type_guard:number".to_string()));
        assert!(
            !t.signature.parameters[0].constraints.contains(&"eq:number".to_string()),
            "typeof comparison must not leak eq:number: {:?}",
            t.signature.parameters[0].constraints
        );
        assert_eq!(t.signature.parameters[1].param_type, "object");
    }

    #[test]
    fn test_oxc_semantic_aliases_shadowing_destructuring_and_cfg_unreachable() {
        let code = r#"
            export function semanticTest(mode: string, count: number, cfg: { retry?: boolean }): number {
                const m = mode;
                const n = count;
                if (m === 'fast' && n > 10) {
                    const helper = (mode: string) => mode === 'shadowed_inner';
                    return helper(m) ? 1 : 2;
                }
                return count;
                if (mode === 'dead_unreachable') {
                    return 99;
                }
            }
        "#;
        let doc = TsPrecheckExtractor::extract_source("src/sem.ts", code).unwrap();
        let t = doc.targets.iter().find(|t| t.id == "semanticTest").unwrap();
        let mode_cs = &t.signature.parameters[0].constraints;
        let count_cs = &t.signature.parameters[1].constraints;

        assert!(mode_cs.contains(&"eq:fast".to_string()), "{:?}", mode_cs);
        assert!(!mode_cs.contains(&"eq:shadowed_inner".to_string()), "shadowed param leaked: {:?}", mode_cs);
        assert!(!mode_cs.contains(&"eq:dead_unreachable".to_string()), "unreachable branch leaked: {:?}", mode_cs);
        assert!(count_cs.contains(&"cmp:>:10".to_string()), "{:?}", count_cs);
        assert!(t.relational_constraints.contains(&"compound:mode == 'fast'&&count > 10".to_string()), "{:?}", t.relational_constraints);
    }

    #[test]
    fn test_oxc_ast_project_metadata_indexing() {
        let code = r#"
            export const ROLES = { ADMIN: 'admin', USER: 'user' } as const;
            export type Role = (typeof ROLES)[keyof typeof ROLES];
            export enum Status { Active = 'ACTIVE', Disabled = 'DISABLED' }
            export type Event = { kind: 'click'; x: number } | { kind: 'key'; code: string };
            export interface Store { fetchItem(id: string): ItemBox; }
        "#;
        let mut idx = ProjectIndex::new();
        TsPrecheckExtractor::index_project_metadata(&mut idx, "src/types.ts", code);
        assert_eq!(
            idx.resolve_literal_alias("Role").unwrap(),
            &[serde_json::json!("admin"), serde_json::json!("user")]
        );
        assert!(idx.resolve_enum("Status").is_some());
        assert!(idx.resolve_discriminated_union("Event").is_some());
        assert_eq!(
            idx.interface_methods.get("Store").unwrap().get("fetchItem").map(|s| s.as_str()),
            Some("ItemBox")
        );
    }

    #[test]
    fn test_oxc_review_fixes_rng_listen_compound_env_and_regex() {
        let code = r#"
            const MODE = process.env.APP_MODE === 'prod' ? 'live' : process.env.FALLBACK_MODE;
            export function makeId(len: number): string {
                const buf = new Uint8Array(len);
                crypto.getRandomValues(buf);
                return buf.join('');
            }
            export class StateBox {
                private static batchIdPattern = /\/(?<batchId>[0-9]+)\?count=/;
                public static getBatchId(url: string): number {
                    const m = url.match(this.batchIdPattern);
                    return m ? 1 : 0;
                }
                public async start(cfg: { useSSE?: boolean; index?: number }, a: number, b: number, c: boolean) {
                    if ((a > 1 || b > 2) && c) {
                        return this.bootServer();
                    }
                    if (!cfg.useSSE) {
                        return false;
                    }
                    if (cfg.index && cfg.index > 3) {
                        return `${MODE}-${cfg.index}`;
                    }
                    return null;
                }
                private bootServer() {
                    return this.io.createIOServer(3000);
                }
            }
            export function inspectErr(err: unknown, src = '') {
                return [err, src];
            }
        "#;
        let doc = TsPrecheckExtractor::extract_source("src/review_fixes.ts", code).unwrap();

        let make_id = doc.targets.iter().find(|t| t.id == "makeId").unwrap();
        assert!(
            make_id.detected_side_effects.iter().any(|e| e.effect_type == "rng"),
            "crypto.getRandomValues should emit rng side effect: {:?}",
            make_id.detected_side_effects
        );

        let batch = doc.targets.iter().find(|t| t.id == "StateBox.getBatchId").unwrap();
        let url_cs = &batch.signature.parameters[0].constraints;
        assert!(
            url_cs.iter().any(|c| c.starts_with("regex:")),
            "static class property regex should resolve on this.batchIdPattern: {:?}",
            url_cs
        );

        let start = doc.targets.iter().find(|t| t.id == "StateBox.start").unwrap();
        assert!(
            start.relational_constraints.iter().any(|r| r == "compound:(a > 1||b > 2)&&c"),
            "compound should parenthesize OR under AND: {:?}",
            start.relational_constraints
        );
        assert!(
            start.detected_side_effects.iter().any(|e| !e.mockable && e.target == "net.listen"),
            "private helper createIOServer should propagate net.listen to caller: {:?}",
            start.detected_side_effects
        );
        let cfg_cs = &start.signature.parameters[0].constraints;
        assert!(
            cfg_cs.contains(&"prop_bool:useSSE:false".to_string())
                && !cfg_cs.contains(&"prop_bool:useSSE:true".to_string()),
            "!cfg.useSSE should emit single false guard, not duplicate true+false: {:?}",
            cfg_cs
        );
        assert!(
            !cfg_cs.iter().any(|c| c.starts_with("prop_bool:index:")),
            "cfg.index && cfg.index > 3 must not emit prop_bool:index: {:?}",
            cfg_cs
        );

        assert!(start.required_env_vars.contains(&"APP_MODE".to_string()), "{:?}", start.required_env_vars);
        assert!(start.required_env_vars.contains(&"FALLBACK_MODE".to_string()), "{:?}", start.required_env_vars);

        let inspect = doc.targets.iter().find(|t| t.id == "inspectErr").unwrap();
        assert_eq!(inspect.signature.parameters[0].param_type, "unknown");
    }

    #[test]
    fn test_oxc_default_export_identifier_and_jsdoc_default_guard() {
        let code = r#"
            /**
             * @param {unknown} err
             * @param {string} [source]
             */
            function handleLocal(err: unknown, source = '') {
                return [err, source];
            }
            export default handleLocal;
        "#;
        let doc = TsPrecheckExtractor::extract_source("src/exported.ts", code).unwrap();
        let t = doc.targets.iter().find(|t| t.id == "handleLocal").expect("export default identifier should promote function");
        assert_eq!(t.signature.parameters[0].param_type, "unknown");
        assert!(
            !t.signature.parameters[1].constraints.contains(&"non-empty".to_string()),
            "default string param should not gain JSDoc non-empty constraint: {:?}",
            t.signature.parameters[1].constraints
        );
    }

    #[test]
    fn test_oxc_iter2_guard_throws_cfg_closures_hex_and_destructure_defaults() {
        let code = r#"
            export function checkHeader(
                header: string,
                code: number,
                { timeout = 100 }: { timeout?: number },
            ): ((c: string) => Promise<void>) {
                if (header.includes('bad_token')) {
                    throw new Error('bad');
                }
                if (code > 0xff || code > 1_000) {
                    return async (c: string) => {
                        throw new TypeError('inner_only');
                    };
                }
                return async () => {};
                const unreachableAlias = code;
                if (unreachableAlias > 9_999) {
                    return async () => {};
                }
            }
        "#;
        let doc = TsPrecheckExtractor::extract_source("src/iter2.ts", code).unwrap();
        let t = doc.targets.iter().find(|t| t.id == "checkHeader").unwrap();

        let h_cs = &t.signature.parameters[0].constraints;
        assert!(
            !h_cs.iter().any(|c| c.contains("bad_token")),
            "throwing guard header.includes('bad_token') must not emit struct_sample: {:?}",
            h_cs
        );

        let code_cs = &t.signature.parameters[1].constraints;
        assert!(code_cs.contains(&"cmp:>:255".to_string()), "{:?}", code_cs);
        assert!(code_cs.contains(&"cmp:>:1000".to_string()), "{:?}", code_cs);
        assert!(!code_cs.contains(&"cmp:>:9999".to_string()), "dead branch leaked: {:?}", code_cs);

        let prog = ast_extract::extract_program(Some("src/iter2.ts"), code).unwrap();
        let fn_meta = prog.functions.iter().find(|f| f.name == "checkHeader").unwrap();
        assert!(
            !fn_meta.throws.iter().any(|e| e == "TypeError"),
            "inner arrow throw must not pollute outer throws: {:?}",
            fn_meta.throws
        );

        let opt_cs = &t.signature.parameters[2].constraints;
        assert!(
            opt_cs.contains(&"prop:timeout".to_string()),
            "defaulted destructured param should track prop:timeout: {:?}",
            opt_cs
        );

        assert_eq!(t.signature.returned_callable_params.len(), 1);
        assert_eq!(t.signature.returned_callable_params[0].param_type, "string");
    }
}
