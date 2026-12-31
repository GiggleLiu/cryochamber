#!/usr/bin/env sh

# Run an agent with Codex.
#   run_agent <log-file> <prompt>
run_agent() {
    output_file=$1
    prompt=$2

    codex exec \
        --enable multi_agent \
        -m "${CODEX_MODEL:-gpt-5.4}" \
        -s danger-full-access \
        "$prompt" 2>&1 | tee "$output_file"
}
