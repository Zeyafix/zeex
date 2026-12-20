use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use crate::lexer::{Language, LexViolation, ViolationKind, scan_source};
use crate::{check_repository, default_repo_root};

type TestResult = Result<(), Box<dyn Error>>;

static TEMP_DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempTestDir {
    path: PathBuf,
}

impl TempTestDir {
    fn create(name: &str) -> Result<Self, Box<dyn Error>> {
        let nanos = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let seq = TEMP_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = default_repo_root()
            .join("temp")
            .join(format!("{name}-{}-{nanos}-{seq}", process::id()));
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn write_file(&self, rel_path: &str, content: &str) -> Result<(), Box<dyn Error>> {
        let full_path = self.path.join(rel_path);
        if let Some(parent) = full_path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(full_path, content)?;
        Ok(())
    }
}

impl Drop for TempTestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[test]
fn rust_lexer_allows_strings_raw_strings_chars_and_lifetimes() {
    let source = concat!(
        "fn example<'a>(input: &'a str) -> (&'a str, char, char, &'static [u8]) {\n",
        "    let url = \"https://example.com/a//b/*not*/\";\n",
        "    let escaped = \"escaped \\\" // /* not a comment */\";\n",
        "    let raw = r#\"https://raw//path /* not */ /// not\"#;\n",
        "    let raw_bytes = br##\"/* still raw */ \"# // not\"##;\n",
        "    let raw_c = cr#\"// c-raw-string\"#;\n",
        "    let bytes = b\"// byte string /* not */\";\n",
        "    let cstr = c\"/* c string */ // not\";\n",
        "    let slash = '/';\n",
        "    let quote = '\"';\n",
        "    let escaped_quote = '\\'';\n",
        "    let unicode = '\\u{1F600}';\n",
        "    let raw_ident = r#match;\n",
        "    let _ = (url, escaped, raw, raw_bytes, raw_c, cstr, unicode, raw_ident);\n",
        "    (input, slash, quote, bytes)\n",
        "}\n",
    );

    assert_eq!(scan_source(Language::Rust, source), Vec::new());
}

#[test]
fn rust_lexer_catches_line_doc_and_nested_block_comments() {
    let source = concat!(
        "/// outer doc\n",
        "//! inner doc\n",
        "fn demo<'a>(_x: &'a str) {\n",
        "    let ok = \"https://example.com/a//b\"; // trailing\n",
        "    /* outer /* nested */ comment */\n",
        "    /** block doc */\n",
        "    let _ = ok;\n",
        "}\n",
    );

    let violations = scan_source(Language::Rust, source);
    assert_eq!(
        violations,
        vec![
            LexViolation {
                kind: ViolationKind::DocComment,
                line: 1,
                column: 1,
            },
            LexViolation {
                kind: ViolationKind::DocComment,
                line: 2,
                column: 1,
            },
            LexViolation {
                kind: ViolationKind::LineComment,
                line: 4,
                column: 42,
            },
            LexViolation {
                kind: ViolationKind::BlockComment,
                line: 5,
                column: 5,
            },
            LexViolation {
                kind: ViolationKind::DocComment,
                line: 6,
                column: 5,
            },
        ]
    );
}

#[test]
fn kotlin_lexer_allows_strings_templates_raw_strings_and_catches_comments_and_bang_bang() {
    let clean = concat!(
        "fun build(active: String?, map: Map<String, String>): String {\n",
        "    val url = \"https://example.com/a//b/*ok*/!!\"\n",
        "    val nested = \"Active tab: ${active ?: \"https://none//ok!!\"}\"\n",
        "    val raw = \"\"\"https://raw//path /* keep */ !!\"\"\"\n",
        "    val extraQuotes = \"\"\"\"quoted // !!\"\"\"\"\n",
        "    val slash = '/'\n",
        "    val lookup = map[\"//key!!\"] ?: nested\n",
        "    return url + raw + extraQuotes + slash + lookup\n",
        "}\n",
    );
    assert_eq!(scan_source(Language::Kotlin, clean), Vec::new());

    let dirty = concat!(
        "// top comment\n",
        "fun bad(value: String?): String {\n",
        "    /* outer /* nested */ block */\n",
        "    val interp = \"v=${value /* inner */}\"\n",
        "    val forced = value!!\n",
        "    val forcedInTemplate = \"${value!!}\"\n",
        "    return interp + forced + forcedInTemplate\n",
        "}\n",
    );
    assert_eq!(
        scan_source(Language::Kotlin, dirty),
        vec![
            LexViolation {
                kind: ViolationKind::LineComment,
                line: 1,
                column: 1,
            },
            LexViolation {
                kind: ViolationKind::BlockComment,
                line: 3,
                column: 5,
            },
            LexViolation {
                kind: ViolationKind::BlockComment,
                line: 4,
                column: 29,
            },
            LexViolation {
                kind: ViolationKind::KotlinNonNullAssertion,
                line: 5,
                column: 23,
            },
            LexViolation {
                kind: ViolationKind::KotlinNonNullAssertion,
                line: 6,
                column: 36,
            },
        ]
    );
}

#[test]
fn typescript_lexer_handles_strings_templates_regexes_and_division() {
    let clean = concat!(
        "const single = 'https://example.com/a//b/*ok*/';\n",
        "const double = \"https://example.com/x//y\";\n",
        "const tpl = `https://${double}/a//b/${`nested // ${single}`}`;\n",
        "const urlRegex = /https?:\\/\\//g;\n",
        "const slashClass = /[//]/;\n",
        "const quoteRegex = /[\"']/;\n",
        "const ratio = (10 + 20) / 5 / 2;\n",
        "export { single, double, tpl, urlRegex, slashClass, quoteRegex, ratio };\n",
    );
    assert_eq!(scan_source(Language::TypeScript, clean), Vec::new());

    let dirty = concat!(
        "const ratio = 10 / 2; // division then comment\n",
        "const tpl = `${ratio /* inline block */}`;\n",
        "/** doc */\n",
    );
    assert_eq!(
        scan_source(Language::TypeScript, dirty),
        vec![
            LexViolation {
                kind: ViolationKind::LineComment,
                line: 1,
                column: 23,
            },
            LexViolation {
                kind: ViolationKind::BlockComment,
                line: 2,
                column: 22,
            },
            LexViolation {
                kind: ViolationKind::DocComment,
                line: 3,
                column: 1,
            },
        ]
    );
}

#[test]
fn css_html_and_xml_lexers_catch_comments_without_false_positives() {
    let clean_css = concat!(
        ":root { --accent: #1f5eff; }\n",
        ".a::before { content: \"/* not a comment */\"; }\n",
        ".b { background: url(https://example.com/bg.png); }\n",
    );
    assert_eq!(scan_source(Language::Css, clean_css), Vec::new());
    assert_eq!(
        scan_source(Language::Css, "body { /* bad */ color: #111; }\n"),
        vec![LexViolation {
            kind: ViolationKind::BlockComment,
            line: 1,
            column: 8,
        }]
    );

    let clean_html = concat!(
        "<!doctype html>\n",
        "<a href=\"https://example.com\" data-raw=\"<!-- not -->\">link</a>\n",
        "<script type=\"module\" src=\"./app.js\"></script>\n",
    );
    assert_eq!(scan_source(Language::Html, clean_html), Vec::new());
    assert_eq!(
        scan_source(
            Language::Html,
            "<!-- bad -->\n<script>\nconst x = 1; // js\n</script>\n<style>/* css */</style>\n"
        ),
        vec![
            LexViolation {
                kind: ViolationKind::MarkupComment,
                line: 1,
                column: 1,
            },
            LexViolation {
                kind: ViolationKind::LineComment,
                line: 3,
                column: 14,
            },
            LexViolation {
                kind: ViolationKind::BlockComment,
                line: 5,
                column: 8,
            },
        ]
    );

    let clean_xml =
        "<?xml version=\"1.0\"?><doc attr=\"<!-- ok -->\"><![CDATA[<!-- ok -->]]></doc>\n";
    assert_eq!(scan_source(Language::Xml, clean_xml), Vec::new());
    assert_eq!(
        scan_source(Language::Xml, "<doc><!-- bad --></doc>\n"),
        vec![LexViolation {
            kind: ViolationKind::MarkupComment,
            line: 1,
            column: 6,
        }]
    );
}

#[test]
fn toml_yaml_and_powershell_lexers_catch_comments_without_false_positives() {
    let clean_toml = concat!(
        "accent = \"#1F5EFF\"\n",
        "url = 'https://example.com#section'\n",
        "multi = \"\"\"\n# inside multiline string\n\"\"\"\n",
        "raw = '''\n# inside multiline literal\n'''\n",
    );
    assert_eq!(scan_source(Language::Toml, clean_toml), Vec::new());
    assert_eq!(
        scan_source(Language::Toml, "accent = \"#1F5EFF\" # trailing\n"),
        vec![LexViolation {
            kind: ViolationKind::HashComment,
            line: 1,
            column: 20,
        }]
    );

    let clean_yaml = concat!(
        "accent: \"#1F5EFF\"\n",
        "single: '# not a comment'\n",
        "url: https://example.com#anchor\n",
        "run: |\n",
        "  echo \"${#items[@]}\"\n",
    );
    assert_eq!(scan_source(Language::Yaml, clean_yaml), Vec::new());
    assert_eq!(
        scan_source(
            Language::Yaml,
            "# full line\nkey: value # inline\nrun: | # header\n  echo ok\n"
        ),
        vec![
            LexViolation {
                kind: ViolationKind::HashComment,
                line: 1,
                column: 1,
            },
            LexViolation {
                kind: ViolationKind::HashComment,
                line: 2,
                column: 12,
            },
            LexViolation {
                kind: ViolationKind::HashComment,
                line: 3,
                column: 8,
            },
        ]
    );

    let clean_ps1 = concat!(
        "$accent = \"#1F5EFF\"\n",
        "$lit = '# not a comment'\n",
        "$here = @\"\n# inside here-string\n\"@\n",
    );
    assert_eq!(scan_source(Language::PowerShell, clean_ps1), Vec::new());
    assert_eq!(
        scan_source(Language::PowerShell, "<# block #>\n$x = 1 # line\n"),
        vec![
            LexViolation {
                kind: ViolationKind::BlockComment,
                line: 1,
                column: 1,
            },
            LexViolation {
                kind: ViolationKind::HashComment,
                line: 2,
                column: 8,
            },
        ]
    );
}

#[test]
fn repository_scan_skips_ignored_dirs_and_reports_exact_paths() -> TestResult {
    let temp = TempTestDir::create("zeex-lint-repo-scan")?;
    temp.write_file(
        "src/ok.rs",
        "pub const URL: &str = \"https://example.com/a//b\";\n",
    )?;
    temp.write_file("src/bad.rs", "pub fn x() {\n    // bad\n}\n")?;
    temp.write_file("android/app/src/main/App.kt", "fun f(x: String?) = x!!\n")?;
    temp.write_file(
        "web/app.ts",
        "export const u = \"https://a//b\"; /* bad */\n",
    )?;
    temp.write_file("target/generated.rs", "// ignored\n")?;
    temp.write_file("temp/scratch.ts", "// ignored\n")?;
    temp.write_file("node_modules/pkg/index.js", "// ignored\n")?;
    temp.write_file("dist/bundle.js", "// ignored\n")?;
    temp.write_file("build/out.kt", "// ignored\n")?;
    temp.write_file(".gradle/cache.kts", "// ignored\n")?;
    temp.write_file("android/gradlew", "#!/bin/sh\n# upstream gradle wrapper\n")?;
    temp.write_file("android/gradlew.bat", "@rem upstream\n")?;

    let report = check_repository(temp.path())?;
    assert_eq!(report.files_scanned, 4);
    assert_eq!(report.violations.len(), 3);

    let formatted: Vec<String> = report.violations.iter().map(ToString::to_string).collect();
    assert_eq!(
        formatted,
        vec![
            "android/app/src/main/App.kt:1:22: forbidden Kotlin non-null assertion (!!)",
            "src/bad.rs:2:5: forbidden line comment",
            "web/app.ts:1:34: forbidden block comment",
        ]
    );
    Ok(())
}

#[test]
fn markdown_is_reserved_for_root_guidance_and_skills() -> TestResult {
    let temp = TempTestDir::create("markdown")?;
    for path in [
        "README.md",
        "AGENTS.md",
        ".agents/skills/test/SKILL.md",
        "temp/report.md",
    ] {
        temp.write_file(path, "allowed")?;
    }
    assert!(check_repository(temp.path())?.is_clean());
    for path in [
        "docs/README.md",
        "src/AGENTS.md",
        ".agents/skills-extra/note.MD",
        "notes.markdown",
    ] {
        temp.write_file(path, "unexpected")?;
        let result = check_repository(temp.path());
        assert!(matches!(result, Err(error) if error.to_string().contains(path)));
        fs::remove_file(temp.path().join(path))?;
    }
    Ok(())
}

#[test]
fn current_zeex_repository_has_zero_comment_and_kotlin_violations() -> TestResult {
    let report = check_repository(&default_repo_root())?;
    assert!(
        report.files_scanned > 0,
        "expected repository scan to find source files"
    );
    assert!(
        report.is_clean(),
        "unexpected lint violations:\n{}",
        report
            .violations
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n")
    );
    Ok(())
}
