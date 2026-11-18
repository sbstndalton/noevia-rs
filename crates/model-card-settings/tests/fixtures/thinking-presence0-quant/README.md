# Example Flash-Next

### Sampling

- Thinking Mode: `temperature=1.0`, `top_p=0.95`, `top_k=20`, `min_p=0.0`, `presence_penalty=0.0`, `repetition_penalty=1.0`
- Instruct (or non-thinking) mode: `temperature=0.7`, `top_p=0.80`, `top_k=20`, `min_p=0.0`, `presence_penalty=1.5`, `repetition_penalty=1.0`

Thinking mode is on by default and can be disabled per request (`enable_thinking`). `reasoning_effort` takes `xhigh` (default), `medium` or `low`. `preserve_thinking` is enabled by default.

### Output length

- Reasoning Content: up to 262,144 tokens.
- Final Response: up to 131,072 tokens.

Context: 262,144 tokens natively.
