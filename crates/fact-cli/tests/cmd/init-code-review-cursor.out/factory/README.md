# web factory

This directory defines the software factory. Each Markdown file is one agent. The frontmatter is its settings. The body is its prompt. `fact` reads the files and infers the flow.

- `_factory.md`: the project tool, the profiles, and the limits. Every agent file inherits from it.
- `coder.md`: outputs: open-pr, comment
- `reviewer.md`: outputs: review, comment · approval after (merge)

## Run it

1. Check the files: `fact validate`.
2. See what would change: `fact plan`.
3. Make it real: `fact apply`.
4. Start a task: add the `factory` label to an issue.

See the flow with `fact graph`. A person always merges.

## GitHub App

Workflow jobs authenticate to GitHub via the `fact` GitHub App using GitHub Actions OIDC (no private key or GitHub secret required). Install the app on your repository at <https://github.com/apps/fact/installations/new>. `fact apply` creates the `fact-agents` GitHub environment restricted to your default branch.

## Secrets

Agent credentials are references, such as `{ secret: FACT_ANTHROPIC_API_KEY }`. Set the value with `fact secrets set NAME`. Never write a value in these files.
