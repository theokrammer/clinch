#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum LangId {
    Php,
    TypeScript,
    JavaScript,
    Custom(String),
}

impl LangId {
    pub fn as_str(&self) -> &str {
        match self {
            LangId::Php => "php",
            LangId::TypeScript => "typescript",
            LangId::JavaScript => "javascript",
            LangId::Custom(s) => s.as_str(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EnumStyle {
    PhpBackedOrUnit,
    JsStringOrNumber,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanguageProfile {
    pub id: LangId,
    pub target_separator: &'static str,
    pub emit_dto_source_file: bool,
    pub enum_style: EnumStyle,
    pub default_exception_type: &'static str,
    pub invalid_arg_exception_type: &'static str,
    pub range_exception_type: &'static str,
    pub strict_null_types: bool,
    pub has_js_special_numbers: bool,
    pub supports_js_automock_props: bool,
    pub supports_date_immutable: bool,
}

impl LanguageProfile {
    pub fn php() -> Self {
        Self {
            id: LangId::Php,
            target_separator: "::",
            emit_dto_source_file: false,
            enum_style: EnumStyle::PhpBackedOrUnit,
            default_exception_type: "RuntimeException",
            invalid_arg_exception_type: "InvalidArgumentException",
            range_exception_type: "InvalidArgumentException",
            strict_null_types: true,
            has_js_special_numbers: false,
            supports_js_automock_props: false,
            supports_date_immutable: true,
        }
    }

    pub fn typescript() -> Self {
        Self {
            id: LangId::TypeScript,
            target_separator: ".",
            emit_dto_source_file: true,
            enum_style: EnumStyle::JsStringOrNumber,
            default_exception_type: "Error",
            invalid_arg_exception_type: "Error",
            range_exception_type: "RangeError",
            strict_null_types: false,
            has_js_special_numbers: true,
            supports_js_automock_props: true,
            supports_date_immutable: false,
        }
    }

    pub fn javascript() -> Self {
        Self {
            id: LangId::JavaScript,
            ..Self::typescript()
        }
    }

    pub fn generic(name: &str) -> Self {
        Self {
            id: LangId::Custom(name.to_ascii_lowercase()),
            target_separator: ".",
            emit_dto_source_file: true,
            enum_style: EnumStyle::JsStringOrNumber,
            default_exception_type: "Error",
            invalid_arg_exception_type: "Error",
            range_exception_type: "Error",
            strict_null_types: false,
            has_js_special_numbers: false,
            supports_js_automock_props: false,
            supports_date_immutable: false,
        }
    }

    pub fn from_lang_name(name: &str) -> Self {
        match name.trim().to_ascii_lowercase().as_str() {
            "php" => Self::php(),
            "typescript" | "ts" => Self::typescript(),
            "javascript" | "js" => Self::javascript(),
            other => Self::generic(other),
        }
    }

    pub fn infer(source_file: &str, target_id: &str) -> Self {
        let lower = source_file.trim().to_ascii_lowercase();
        if let Some((_, ext)) = lower.rsplit_once('.') {
            return match ext {
                "php" => Self::php(),
                "ts" | "tsx" | "mts" | "cts" => Self::typescript(),
                "js" | "jsx" | "mjs" | "cjs" => Self::javascript(),
                other => Self::generic(other),
            };
        }
        if target_id.contains("::") {
            Self::php()
        } else {
            Self::typescript()
        }
    }

    pub fn is_php(&self) -> bool {
        self.id == LangId::Php
    }

    pub fn is_js_like(&self) -> bool {
        matches!(self.id, LangId::TypeScript | LangId::JavaScript)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_language_profile_infer_avoids_non_php_colon_misclassification() {
        assert_eq!(LanguageProfile::infer("src/Order.php", "Order.run").id, LangId::Php);
        assert_eq!(LanguageProfile::infer("src/app.ts", "App::run").id, LangId::TypeScript);
        assert_eq!(LanguageProfile::infer("src/lib.rs", "Crate::Foo::bar").id, LangId::Custom("rs".to_string()));
        assert_eq!(LanguageProfile::infer("pkg/service.py", "Service.run").id, LangId::Custom("py".to_string()));
        assert_eq!(LanguageProfile::infer("pkg/service.go", "Service.Run").id, LangId::Custom("go".to_string()));
        assert_eq!(LanguageProfile::infer("", "App\\Service::run").id, LangId::Php);
        assert_eq!(LanguageProfile::infer("", "OrderService.charge").id, LangId::TypeScript);
        assert!(LanguageProfile::php().strict_null_types);
        assert!(!LanguageProfile::typescript().strict_null_types);
    }
}
