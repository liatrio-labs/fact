# web factory

This directory defines the software factory. Each Markdown file is one agent. The frontmatter is its settings. The body is its prompt. `mw` reads the files and infers the flow.

- `_factory.md`: the tracker, the profiles, and the limits. Every agent file inherits from it.
- `planner.md`: outputs: comment
- `coder.md`: outputs: open-pr, comment · approval before
- `reviewer.md`: outputs: review, comment · approval after (merge)

## Run it

1. Check the files: `mw validate`.
2. See what would change: `mw plan`.
3. Make it real: `mw apply`.
4. Start a task: add the `factory` label to an issue.

See the flow with `mw graph`. A person always merges.

## Secrets

Agent credentials are references, such as `{ secret: MW_ANTHROPIC_API_KEY }`. Set the value with `mw secrets set NAME`. Never write a value in these files.
