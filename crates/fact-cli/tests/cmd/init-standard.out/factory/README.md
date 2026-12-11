# web factory

This directory defines the software factory. Each Markdown file is one agent. The frontmatter is its settings. The body is its prompt. `fact` reads the files and infers the flow.

- `_factory.md`: the project tool, the profiles, and the limits. Every agent file inherits from it.
- `planner.md`: outputs: comment
- `coder.md`: outputs: open-pr, comment · approval before
- `reviewer.md`: outputs: review, comment · approval after (merge)

## Run it

1. Check the files: `fact validate`.
2. See what would change: `fact plan`.
3. Make it real: `fact apply`.
4. Start a task: add the `factory` label to an issue.

See the flow with `fact graph`. A person always merges.

## GitHub App

Workflow jobs authenticate to GitHub via the `fact` GitHub App using GitHub Actions OIDC (no private key or GitHub secret required). Install the app on your repository at <https://github.com/apps/fact/installations/new>. `fact apply` creates the `fact-agents` GitHub environment restricted to your default branch.

## Claude Managed Agents

The `claude-managed` stages run as Claude Managed Agents sessions. Their jobs sign in to the Claude API with the GitHub OIDC token of the `fact-agents` environment, so there is no Anthropic API key to store. `fact apply` creates one agent for each stage, the environment the sessions run in, and the `fact-agents` GitHub environment.

`fact plan` prints the workload identity issuer and rule to add in the Claude Console. Put the rule id and your organization id in `identities.anthropic` in `_factory.md`:

```yaml
identities:
  anthropic:
    federation-rule: fdrl_...
    organization: <organization uuid>
```

Then `fact apply` sets the Actions variables that the jobs read.
