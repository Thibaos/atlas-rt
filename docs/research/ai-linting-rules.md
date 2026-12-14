# AI linting rules and Rust enforcement

> Research note for the workspace simplification pass.
> Checked 2026-12-14 against the working tree and the sources below. Lint config is a snapshot.
> Updated after the pass applied the Clippy part of the recommendation; see ADR 0026.

## Executive answer

"AI linting rules" is not a named standard. It is a loose label for recent linters that look for patterns AI coding agents leave behind: comments that restate code, empty error handlers, unchecked casts, long functions, deep nesting, duplicate logic, placeholder code and hardcoded secrets. The concrete rule lists live in young projects, mostly for JS/TS and Python. I found one Rust-targeted linter, deslopfy, and it has an explicit rule set.

For atlas-rt the useful move is to borrow rules, not tools. Clippy already covers most structural checks through the pedantic and nursery groups. The gaps worth closing are comments that restate or narrate code, duplicate function bodies, bool literals at call sites, swallowed errors and secrets. deslopfy covers several of those, but it is new and syntax-only. Abstraction count and String-typed state have no credible off-the-shelf lint and should stay review-only unless the team writes one narrow custom rule.

## What the AI-first projects define

| Project | Scope | Rule surface |
|---|---|---|
| [Vibecheck](https://github.com/yuvrajangadsingh/vibecheck) | JS/TS/Python, regex-based | The [Show HN post](https://news.ycombinator.com/item?id=47398197) announced 24 rules; the README lists 40. Its groups are security, error handling, code quality, AI tells and framework. |
| [Sloppylint](https://github.com/rsionnach/sloppylint) | Python | Groups findings as Noise, Lies, Soul and Structure. Claims 100+ cross-language patterns, duplicate detection and dead-code detection. The README shows examples but not a complete rule-ID table. |
| [Grain](https://github.com/mmartoccia/grain) | Python, Markdown, commit messages | Seven Python rules, five Markdown rules, three commit rules and custom regex rules. |
| [KarpeSlop](https://github.com/CodeDeficient/KarpeSlop) | JS/TS | A Noise/Lies/Soul score with rules for restating comments, empty catch blocks, placeholder bodies and unsafe casts. The README calls it a work in progress and says some findings will be wrong. |
| [Deslopfy](https://github.com/Miki000000/deslopfy) | Rust | A syntax-only parser with import resolution. Rules are tiered core, default and opt-in. Groups are comments, async, errors, tests, security, names, slop and collections. |

Most of these rules are familiar quality checks with an AI label. The distinctive additions are prose comment heuristics, placeholder and narration detection, and hallucinated imports. The projects disagree on severity and thresholds, so this is a collection, not a specification. Vibecheck calls its own approach a regex first pass and its author says regex is brittle for edge cases. Grain says it does not replace ruff, pylint or semgrep. Deslopfy says Clippy covers checks that need types and it covers name- and structure-level checks.

Deslopfy is also new. GitHub reports its repository created on 2026-11-29, and its extension API is still 0.x.

## Rule groups

These are the rules that map to the simplicity and typing goals. The full lists are in the linked READMEs.

- **Comments.** Vibecheck has `no-obvious-comments`, `no-narrator-comments`, `no-step-comments`, `no-section-dividers`, `no-hedging-comments` and `no-ai-attribution`. Grain has `OBVIOUS_COMMENT`, `RESTATED_DOCSTRING` and `VAGUE_TODO`. Deslopfy has `redundant-comment`, `redundant-doc`, `narrative-comment`, `commented-out-code`, `todo-marker` and `deferral-phrase` on by default, with `comment-without-why`, `step-comment` and `hedge-comment` as opt-ins.

- **Error handling.** Vibecheck has `no-empty-catch`, `no-console-error-only`, `no-swallowed-promise`, `no-vague-error`, `no-bare-except`, `no-pass-except` and `no-py-log-swallow`. Grain has `NAKED_EXCEPT`. Deslopfy has `drop-call-result`, `swallowed-error`, `result-to-default`, plus opt-ins `generic-error-message`, `opaque-error-type`, `if-let-ok-without-else` and `log-without-cause`.

- **Types and state.** Vibecheck has `no-ts-any`, `no-double-assertion`, `no-type-ignore-blanket` and `no-unused-protocol`. Grain has `SINGLE_IMPL_ABC` for an abstract base class with one concrete implementation, and `GENERIC_VARNAME`. Deslopfy has `bool-literal-arg`, `blanket-expect` and `opaque-error-type`. Sloppylint names single-method classes. None of the sampled rule lists has a rule for String-typed state; `no-ts-any` is the closest JS/TS typing rule.

- **Structure and duplication.** Vibecheck has `no-god-function` for functions over 80 lines and `no-deep-nesting` for 4+ levels. Grain has `VAGUE_TODO` and `GENERIC_VARNAME`. Deslopfy has `duplicate-fn-body`, `duplicate-const`, `write-only-field`, `silenced-dead-code`, `version-suffix-ident` and `unused-underscore-param`. `duplicate-fn-body` looks for bodies of 40+ tokens after renaming locals and parameters, within a crate. `silenced-dead-code` is opt-in. Sloppylint detects duplicate and dead code.

- **Security and placeholders.** Vibecheck has `no-hardcoded-secrets`, `no-sql-concat`, `no-eval`, `no-innerhtml` and Python variants, plus `no-hallucinated-import-js`, `no-hallucinated-import-py`, `no-stub-function` and `no-ai-todo`. Deslopfy has `secret-in-debug`, `sql-format`, `hardcoded-secret`, `shell-format`, `unresolved-glob`, `todo-marker` and `deferral-phrase`; `hardcoded-secret` and `shell-format` are opt-ins.

No sampled project defines a general "abstraction count" rule. Grain's `SINGLE_IMPL_ABC` and deslopfy's `write-only-field` are the closest direct checks.

## What Rust can enforce

| Goal | Clippy or Cargo lint | Gap |
|---|---|---|
| Fewer branches and shorter functions | `clippy::too_many_lines` (pedantic, default 100 lines); `clippy::excessive_nesting` (complexity, disabled until `clippy.toml` sets a threshold). `clippy::cognitive_complexity` exists, but its source says it is not a real measure and recommends `excessive_nesting` and `too_many_lines` instead. | Thresholds are choices. Vibecheck uses 80 lines and 4+ levels. |
| Discriminated unions and boolean state | `clippy::struct_excessive_bools` and `clippy::fn_params_excessive_bools` (pedantic, default threshold 3); their docs recommend a two-variant enum or state machine. `clippy::wildcard_enum_match_arm` (restriction) rejects wildcard arms on enums. Deslopfy's `bool-literal-arg` catches bool literals at call sites. | String-typed state has no lint. `clippy::disallowed_types` can ban `String`, but cannot target state positions only. |
| Strict casts, the `as any` analogue | `clippy::as_conversions` (restriction) covers every `as` conversion. Pedantic cast lints cover lossy casts; atlas-rt explicitly allows `cast_precision_loss`. | Rust has no `any` type in the TypeScript sense; `std::any::Any` has no dedicated Clippy lint. Acceptable casts remain a policy choice. |
| Comments that restate code | No Clippy lint. Rustc's `unused_doc_comments` (warn by default) catches doc comments that are not attached to an item. | Deslopfy's `redundant-comment`, `redundant-doc` and `narrative-comment` cover more. Otherwise review-only. |
| Less duplication | `clippy::match_same_arms` (pedantic), `if_same_then_else` (style), `ifs_same_cond` (correctness) and `branches_sharing_code` (nursery) catch local copies. | Deslopfy's `duplicate-fn-body` and `duplicate-const` catch function and const copies within a crate. jscpd catches token and similarity clones across files. Its semantic clone mode is experimental and should not be a gate. |
| Fewer abstractions and less indirection | No lint counts abstractions or single-implementation traits. `clippy::single_call_fn` (restriction) finds one-use functions, but its source warns to expect many allows. `type_complexity` and `unnecessary_wraps` cover type and wrapper excess. | Review-only, or a narrow custom AST rule. There is no standard numeric cap. |
| Empty catches and swallowed errors | Rustc's `unused_must_use` (warn by default); `clippy::let_underscore_must_use` (restriction) catches `let _ =` on a must-use value; `clippy::match_wild_err_arm` (pedantic) catches `Err(_)` arms with drastic actions. | Rust has no exceptions. Deslopfy adds `drop-call-result`, `swallowed-error` and `result-to-default`. |
| Hardcoded secrets and placeholders | No Clippy secret lint. The Clippy `todo`, `unimplemented` and `unreachable` lints are already denied in both crates. | Use gitleaks or Betterleaks. Deslopfy adds `secret-in-debug`, `hardcoded-secret` (opt-in), `todo-marker` and `deferral-phrase`. |

## Current atlas-rt state

The simplification pass (ADR 0026) replaced the blanket `pedantic` and `nursery` groups with a curated list shared by both crates. `unwrap_used`, `expect_used`, `unreachable`, `unimplemented`, `todo`, `unchecked_time_subtraction`, `string_slice`, `panic_in_result_fn`, `exit`, `excessive_nesting`, `wildcard_enum_match_arm`, `let_underscore_must_use` and `too_many_lines` are denied. `as_conversions` and `too_many_arguments` remain allowed. `clippy.toml` sets thresholds of 100 lines, 5 nesting levels and 2 bools. Rustc's `unused_must_use` and `unused_doc_comments` are denied in both crates. `cargo clippy -p atlas-rt --lib --bins` and `cargo clippy -p atlas-rt-godot --lib` pass, with four documented `#[expect]` lint exceptions in the Vulkan context setup, region rebuild and simulation run loop.

## Recommendation for atlas-rt

1. **Make the two lint sets comparable.** Any rule added to the root workspace table reaches only `atlas-rt`. Decide whether `atlas-rt-godot` should inherit the workspace lints or repeat the selected rules. Full inheritance may surface many new pedantic findings, so adding only the selected rules to both crates is the lower-risk move.

2. **Add a small Clippy set for branches, bools and enums.** In a new `clippy.toml`, set `excessive-nesting-threshold = 3` (use 4 if the impl block count makes 3 noisy) and lower `max-struct-bools` and `max-fn-params-bools` from 3 to 1. Deny `clippy::excessive_nesting`, `clippy::wildcard_enum_match_arm`, `clippy::let_underscore_must_use` and rustc's `unused_must_use`. Consider `unused_doc_comments` as well. For existing exceptions, use `#[expect(..., reason = "...")]`. Do not enable `cognitive_complexity`; its own source says it is not a real measure and recommends the length and nesting lints. If fewer lines are the goal, lower `too-many-lines-threshold` from 100 to 80.

3. **Decide the cast policy.** `as_conversions` and `cast_precision_loss` are explicitly allowed in atlas-rt. If the `as any` analogue matters, set `as_conversions = "deny"` and remove the `cast_precision_loss` allow, with targeted `#[expect]` attributes in numeric rendering code. This is the closest Rust equivalent; there is no TypeScript `any` type to ban.

4. **Trial deslopfy on new and changed code, not as a blanket gate.** It is the only Rust-targeted tool found in this search, and its rule set covers the gaps Clippy leaves. Start with `redundant-comment`, `redundant-doc`, `narrative-comment`, `duplicate-fn-body`, `duplicate-const`, `write-only-field`, `bool-literal-arg`, `drop-call-result`, `swallowed-error`, `result-to-default`, `secret-in-debug`, `todo-marker` and `deferral-phrase`. Add opt-ins such as `silenced-dead-code`, `opaque-error-type` and `comment-without-why` only after measuring findings on this tree. The tool is new and syntax-only, and its tiering was measured on other code, not atlas-rt.

5. **Keep abstraction count and String-typed state review-only for now.** No sampled rule or lint counts abstractions, and none recognizes stringly typed state. `clippy::single_call_fn` can list one-use functions, but expect many allowed exceptions. Grain's `SINGLE_IMPL_ABC` has a Rust analogue, a trait with one local implementation, but automating it needs a custom AST rule with exemptions for external implementors and trait objects. A narrow custom rule can be justified after a review finds repeated cases; a numeric cap cannot.

6. **Use secret scanning, and jscpd only where it adds signal.** Local branch duplication is already covered by Clippy. deslopfy covers same-crate function-body duplication. If duplication crosses the two crates or survives renaming, jscpd can scan the workspace with its Rust tokenizer and `--similarity`, gated by its baseline so existing clones do not break the build. For secrets, add gitleaks or its successor Betterleaks in pre-commit or CI. Gitleaks' README now marks it feature complete and points to Betterleaks.

The comments in [AGENTS.md](../../AGENTS.md) already ask for minimal in-code documentation and self-descriptive code. Deslopfy's default comment rules match that guidance; a regex comment checker would not.

## Sources

- Vibecheck: [Show HN post](https://news.ycombinator.com/item?id=47398197), [README](https://github.com/yuvrajangadsingh/vibecheck). The post says 24 rules, regex-based scanning and "not a replacement for ESLint"; the README now lists 40 rules and says it uses regex, no AST parsing and no external APIs.
- Sloppylint: [README](https://github.com/rsionnach/sloppylint). It describes Noise, Lies, Soul and Structure, claims 100+ cross-language patterns, and says it complements Pylint, Flake8, Ruff, mypy, pyright, Bandit and Semgrep.
- Grain: [README](https://github.com/mmartoccia/grain). It lists the Python, Markdown and commit rules and says it is Python-only for now.
- KarpeSlop: [README](https://github.com/CodeDeficient/KarpeSlop). It defines the Noise/Lies/Soul axes, lists rules in each, and says the project is a work in progress.
- Deslopfy: [README](https://github.com/Miki000000/deslopfy) and [rule table](https://github.com/Miki000000/deslopfy/blob/main/docs/rules.mdx). It says it parses with `ra_ap_syntax`, has no type information, tiers rules by measured false positives, and is meant to run alongside Clippy. [GitHub metadata](https://api.github.com/repos/Miki000000/deslopfy) gives the creation date of 2026-11-29.
- Clippy: [lint configuration](https://doc.rust-lang.org/clippy/lint_configuration.html) for the thresholds; [excessive_nesting](https://github.com/rust-lang/rust-clippy/blob/master/clippy_lints/src/excessive_nesting.rs), [excessive_bools](https://github.com/rust-lang/rust-clippy/blob/master/clippy_lints/src/excessive_bools.rs), [functions](https://github.com/rust-lang/rust-clippy/blob/master/clippy_lints/src/functions/mod.rs) and [cognitive_complexity](https://github.com/rust-lang/rust-clippy/blob/master/clippy_lints/src/cognitive_complexity.rs) for the lint groups and thresholds; [matches](https://github.com/rust-lang/rust-clippy/blob/master/clippy_lints/src/matches/mod.rs) and [ifs](https://github.com/rust-lang/rust-clippy/blob/master/clippy_lints/src/ifs/mod.rs) for duplicate-arm and branch lints; [let_underscore](https://github.com/rust-lang/rust-clippy/blob/master/clippy_lints/src/let_underscore.rs) and [single_call_fn](https://github.com/rust-lang/rust-clippy/blob/master/clippy_lints/src/single_call_fn.rs).
- Rustc: [warn-by-default lints](https://doc.rust-lang.org/rustc/lints/listing/warn-by-default.html) and [allowed-by-default lints](https://doc.rust-lang.org/rustc/lints/listing/allowed-by-default.html) for `unused_must_use`, `unused_doc_comments` and `unused_results`.
- jscpd: [README](https://github.com/kucherenko/jscpd). It documents Rust tokenization, `--similarity`, clone baselines and a Rust engine.
- Gitleaks: [README](https://github.com/gitleaks/gitleaks) and [default config](https://github.com/gitleaks/gitleaks/blob/master/config/gitleaks.toml). The README says the tool is feature complete and points to Betterleaks. Betterleaks: [README](https://github.com/betterleaks/betterleaks).
