# Example Flint Preview

| Setting | Value |
|---|---|
| Temperature | 1.0 |
| Top-p / top-k | 0.95 / 20 |
| Output budget for hard problems | At least 32768 tokens, including reasoning |
| Context | 262,144 tokens, including prompt and generated output |

There is no thinking toggle: no switch exists and the model always reasons. Preserve returned `reasoning_content` in conversation history.

The bundled agent configs use a configurable 65,536-token generation budget.

```sh
llama-server -m model.gguf -c 262144 -np 1 -fa on -ctk f16 -ctv f16 --jinja --temp 1 --top-p 0.95 --top-k 20 --min-p 0
```
