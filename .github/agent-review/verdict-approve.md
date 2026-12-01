# Verdict Template - Approve

Use when no blocking issues found.

Output markdown exactly:

## Verdict

Approve

## Summary

Short paragraph: what changed, why safe.

## Findings

- None blocking. List minor nits as `file:line - INFO - message` if any, else `None`.

## Suggestions

- Optional minimal patch snippets only. No commits.

## Checklist

- [x] Minimal diff
- [x] Conventional Commits valid
- [x] PR template filled
- [x] fmt / clippy / test / build risks checked
- [x] No secrets leak
