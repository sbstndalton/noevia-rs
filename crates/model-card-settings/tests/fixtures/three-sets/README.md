# Example 35B-A3B

## Sampling

- Thinking mode for general tasks: `temperature=1.0`, `top_p=0.95`, `top_k=20`, `min_p=0.0`, `presence_penalty=1.5`, `repetition_penalty=1.0`
- Thinking mode for precise coding tasks (e.g., WebDev): `temperature=0.6`, `top_p=0.95`, `top_k=20`, `min_p=0.0`, `presence_penalty=0.0`, `repetition_penalty=1.0`
- Instruct (or non-thinking) mode: `temperature=0.7`, `top_p=0.80`, `top_k=20`, `min_p=0.0`, `presence_penalty=1.5`, `repetition_penalty=1.0`

Thinking is on by default and is switched off with `enable_thinking: false`. A new `preserve_thinking` kwarg (default off) keeps earlier reasoning.

We recommend using an output length of 32,768 tokens for most queries, and 81,920 tokens for competitions.

Context length: 262,144 natively. We advise to keep a context length of at least 128K tokens to preserve thinking capabilities.
