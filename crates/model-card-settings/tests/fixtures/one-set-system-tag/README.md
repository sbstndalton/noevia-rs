---
license: other
pipeline_tag: image-text-to-text
---
# Example 31B

## Best Practices

### Sampling parameters

Use the following standardized sampling configuration across all use cases:

* `temperature=1.0`
* `top_p=0.95`
* `top_k=64`

### Thinking

Thinking is enabled by including the `<|think|>` token at the start of the system prompt. To disable thinking, remove the token.

Thoughts from previous model turns must *not be added*, with the exception of tool call turns.

### Usage

```python
outputs = model.generate(**inputs, max_new_tokens=1024)
```

Context: 256K tokens.
