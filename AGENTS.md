# Agent instructions

## Git and GitHub

- Never merge anything. Do not merge pull requests, branches, tags, or changes into another branch.
- Do not run `gh pr merge`, `git merge`, `git pull` that integrates changes, or any equivalent command.
- Creating or updating a pull request is allowed only when explicitly requested. Merging still requires a separate, explicit instruction.
- This rule overrides any prior convenience, admin override, or implied next step.
- Write every commit message as a Conventional Commit that passes commitlint. Types, scopes and header limit live in `CONTRIBUTING.md`; enforce them with `commitlint.config.js`. Verify the message before committing.

## Pull Requests and Issues

- Agents must use templates: never open a blank PR or blank issue when a template exists.
- PRs must use `.github/PULL_REQUEST_TEMPLATE.md`: fill Summary, Evidence with Before/After plus verification commands, Merge Danger with Door and Blast Radius, Developer Checklist.
- Issues must use `.github/ISSUE_TEMPLATE/`: `bug_report.yml` for bugs, `feature_request.yml` for features. Fill all required fields.
- Do not skip checklist items. Mark done only when verified locally.

## Language

- Everything must be in English: issues, pull requests, documentation, code comments, commit messages, and agent responses.
- This applies even when the request is written in another language. Do not translate repository content into other languages.
