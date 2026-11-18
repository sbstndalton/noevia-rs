# Example 74B A9B 24GB GGUF

| Setting | Value |
|---|---|
| Recommended Sampling | Text: temperature 1.0, top_p 0.95 |
| Reasoning | on or off, same sampling |

Set `enable_thinking` to `False` to disable reasoning. For medium reasoning effort, use `{"enable_thinking": True, "medium_effort": True}`. Reasoning tokens and the final answer share the `max_tokens` budget.

```python
resp = client.chat.completions.create(model="m", messages=msgs, max_tokens=16384)
if resp.choices[0].finish_reason == "length":
    raise RuntimeError("cut off")
```

Context: Up to 256K tokens. Recipes use `--jinja --flash-attn on`.
