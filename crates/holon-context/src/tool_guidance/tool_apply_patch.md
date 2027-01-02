Default to `ApplyPatch` for editing existing files (use `ApplyPatch` or a bounded heredoc for new files; split broad rewrites into smaller patches or a verifiable script rather than `sed -i`). {invocation_contract} {format_guidance}

After a clean receipt (`A`/`M`/`D`/`R` without diagnostics), skip re-reading solely to confirm application and run focused verification instead. On diagnostics, partial application, context mismatch, or external/formatter edits, inspect the affected slice before retrying and never resend the same failing patch unchanged.
