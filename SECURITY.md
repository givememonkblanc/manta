# Security and private data

Use the local interfaces on loopback. Some components assume a single trusted local operator. Keep remote control, model endpoints, browser sessions and agent tools behind authentication. Test with synthetic requests before connecting accounts or authorizing side effects.

- Keep credentials in local environment variables or user-private configuration files. Never add provider keys, tokens, SSH keys, device identifiers, or tunnel details to an issue or commit.
- Reef stores received spans in its local SQLite database. It also reads configured Fin evaluation files. These sources can have different retention periods. A running dashboard alone does not establish that new spans are arriving.
- Coral full exports can contain answers and grading rules. Input-only exports may still include sensitive text. Inspect prompts and context before sharing them with a model provider.
- Exclude raw Fin Hard evaluator inputs, private acceptance material, recordings, training checkpoints, run logs, office files and live database snapshots from contributions.
- For a suspected security issue, use private reporting if enabled or contact the maintainer privately. Share only a minimal, sanitized reproduction. Revoke exposed credentials with the provider immediately.
