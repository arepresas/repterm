# Verdict Template - Request Changes

Use when blocking issues found.

Output markdown exactly:

## Verdict

Request changes

## Summary

Short paragraph: what breaks, why blocks merge.

## Findings

List each as `file:line - SEVERITY - message`.
Severities: BLOCKER, HIGH, MEDIUM, LOW, INFO.
Example:

- `src/app.rs:42 - BLOCKER - unwrap on user input path`
- `src/chat.rs:101 - HIGH - missing test for new branch`

## Suggestions

Minimal patch snippets per finding. Keep small. No commits.

```diff
# file:line
- old
+ new
```

## Checklist

- [ ] Minimal diff
- [ ] Conventional Commits valid
- [ ] PR template filled
- [ ] fmt / clippy / test / build risks checked
- [ ] No secrets leak
