// Coherence: contradictions, completeness and sentence structure of the response.
//
// Ported from an earlier Goodput project's eval_coherence plugin: the
// heuristics are unchanged (string trims, replaces and index_of fixed to
// Rhai's semantics); the hook is replaced by `score(span)`.
// `score` returns () when the span has nothing to score.

// Helper function to check if text contains contradictions
fn has_contradictions(text) {
    // Simple heuristic-based contradiction detection
    // In production, this would use an ML model

    let contradiction_patterns = [
        ["always", "never"],
        ["all", "none"],
        ["everything", "nothing"],
        ["yes", "no"],
        ["true", "false"],
        ["correct", "incorrect"],
        ["possible", "impossible"]
    ];

    let lower_text = text.to_lower();

    for pattern in contradiction_patterns {
        let first = pattern[0];
        let second = pattern[1];

        // Check if both contradicting terms appear in the text
        if lower_text.contains(first) && lower_text.contains(second) {
            // Simple distance check - if they appear close to each other, it might be a contradiction
            let first_pos = lower_text.index_of(first);
            let second_pos = lower_text.index_of(second);

            if first_pos != () && second_pos != () {
                let distance = if first_pos < second_pos {
                    second_pos - first_pos
                } else {
                    first_pos - second_pos
                };

                // If contradicting terms appear within 100 characters, flag it
                if distance < 100 {
                    return true;
                }
            }
        }
    }

    return false;
}

// Helper function to calculate sentence count
fn count_sentences(text) {
    let sentence_endings = [". ", "! ", "? ", ".\n", "!\n", "?\n"];
    let count = 0;

    for ending in sentence_endings {
        let pos = 0;
        loop {
            pos = text.index_of(ending, pos);
            if pos < 0 {
                break;
            }
            count += 1;
            pos += ending.len();
        }
    }

    // Add 1 if text doesn't end with punctuation
    if count == 0 && text.len() > 0 {
        count = 1;
    }

    return count;
}

// Helper function to check response completeness
fn is_complete(text) {
    if text.len() == 0 {
        return false;
    }

    // Check if response ends properly
    let trimmed = text;
    trimmed.trim();
    let last_char = trimmed[trimmed.len() - 1];

    if last_char == "." || last_char == "!" || last_char == "?" || last_char == "\"" || last_char == ")" {
        return true;
    }

    return false;
}

// Calculate coherence score
fn calculate_coherence_score(text) {
    if text.len() == 0 {
        return 0.0;
    }

    let score = 1.0;

    // Penalty for contradictions
    if has_contradictions(text) {
        score -= 0.3;
    }

    // Penalty for incompleteness
    if !is_complete(text) {
        score -= 0.2;
    }

    // Penalty for very short responses (likely incomplete)
    if text.len() < 20 {
        score -= 0.2;
    }

    // Penalty for extremely long responses without structure
    let sentences = count_sentences(text);
    if text.len() > 1000 && sentences < 3 {
        score -= 0.15;
    }

    // Ensure score is between 0 and 1
    if score < 0.0 {
        score = 0.0;
    }

    return score;
}

fn info() {
    #{ name: "coherence", description: "Contradictions, completeness and structure of the response", threshold: 0.7 }
}

fn score(span) {
    if span.output == "" { return (); }
    #{
        score: calculate_coherence_score(span.output),
        has_contradictions: has_contradictions(span.output),
        is_complete: is_complete(span.output)
    }
}
