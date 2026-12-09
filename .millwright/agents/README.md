# millwright factory

This directory defines the dogfood software factory for `liatrio-labs/millwright`. Each Markdown file is one agent. The frontmatter is its settings. The body is its prompt. `mw` reads the files and infers the flow.

- `_factory.md`: the project tool, the profiles, and the limits. Every agent file inherits from it.
- `planner.md`: outputs: comment
- `coder.md`: outputs: open-pr, comment · approval before
- `reviewer.md`: outputs: review, comment · approval after (merge)

## Offline checks

1. Check the files and lock: `mw validate --strict --locked`.
2. Inspect the flow graph: `mw graph`.

## Deploying on GitHub

Generated workflows in `.github/workflows/mw-*.yml` are deployed once the repository has:

1. A tagged release whose pinned `liatrio-labs/millwright/setup` SHA contains `setup/action.yml`.
2. The `millwright` GitHub App installed on the repository (`https://github.com/apps/millwright/installations/new`) — no private key or GitHub secret required.
3. The agent secret set (`mw secrets set MW_ANTHROPIC_API_KEY`).
4. Branch protection and `.github/CODEOWNERS` covering `.millwright/agents/` and `.github/workflows/`.
5. `mw apply` run to write `.github/workflows/mw-*.yml` and commit them, then an issue labeled `factory` to deliver a reviewed pull request for a human to merge.

See the flow with `mw graph`. A person always merges.
