---
license: other
pipeline_tag: text-generation
tags:
  - edge
---
# Example 1.7B

## Recommended generation settings

- **General** (chat, tool use, agents, coding): `temperature=0.1,top_k=50, repetition_penalty=1.1`
- **Math & STEM**: `temperature=1.0, top_p=0.95, top_k=20`

## Reasoning

Reasoning is enabled by default. You can set `enable_thinking=False` to disable thinking traces, but this behavior can be inconsistent, especially for reasoning-heavy tasks.

## Quick start

```python
outputs = model.generate(input_ids, max_new_tokens=2048)
```

Context: 256K tokens (input + output).

## GGUF

`llama-cli -m model-Q4_K_M.gguf --jinja --temp 0.1 --top-k 50 --repeat-penalty 1.1`
