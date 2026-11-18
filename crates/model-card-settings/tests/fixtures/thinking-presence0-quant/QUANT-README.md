# Example Flash-Next GSQ GGUF

No sampling changes from the base card. Coder numbers are measured at xhigh reasoning effort.

Run notes: `llama-server -m model.gguf -lm mmap --lazy-mode on --jinja`, so the n-gram shard stays on disk.
