---
license: apache-2.0
library_name: transformers
---
# Example 4B

## Best Practices

1. **Sampling Parameters**:
   - We suggest using the following sets of sampling parameters depending on the mode and task type:
     - Thinking mode for general tasks: `temperature=1.0`, `top_p=0.95`, `top_k=20`, `min_p=0.0`, `presence_penalty=1.5`, `repetition_penalty=1.0`
     - Thinking mode for precise coding tasks (e.g., WebDev): `temperature=0.6`, `top_p=0.95`, `top_k=20`, `min_p=0.0`, `presence_penalty=0.0`, `repetition_penalty=1.0`
     - Instruct (or non-thinking) mode for general tasks: `temperature=0.7`, `top_p=0.8`, `top_k=20`, `min_p=0.0`, `presence_penalty=1.5`, `repetition_penalty=1.0`
     - Instruct (or non-thinking) mode for reasoning tasks: `temperature=1.0`, `top_p=1.0`, `top_k=40`, `min_p=0.0`, `presence_penalty=2.0`, `repetition_penalty=1.0`
2. **Adequate Output Length**: We recommend using an output length of 32,768 tokens for most queries. For benchmarking on highly complex problems, such as those found in math and programming competitions, we suggest setting the max output length to 81,920 tokens.

The models operate in thinking mode by default. To switch it off, pass `chat_template_kwargs: {"enable_thinking": false}`.

Context length: 262,144 natively and extensible up to 1,010,000 tokens.
