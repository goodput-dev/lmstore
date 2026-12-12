// Length: is the response length appropriate for the request?
//
// Ported from an earlier Goodput project's eval_length plugin: the
// heuristics are unchanged (string trims, replaces and index_of fixed to
// Rhai's semantics); the hook is replaced by `score(span)`.
// `score` returns () when the span has nothing to score.

// Helper function to count words
fn count_words(text) {
    if text.len() == 0 {
        return 0;
    }

    let words = text.split(" ");
    let count = 0;

    for word in words {
        let trimmed = word;
        trimmed.trim();
        if trimmed.len() > 0 {
            count += 1;
        }
    }

    return count;
}

// Helper function to count sentences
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

    // Add 1 if text doesn't end with punctuation but has content
    if count == 0 && text.len() > 0 {
        count = 1;
    }

    return count;
}

// Determine expected response length category based on input
fn classify_input_type(input) {
    let lower_input = input.to_lower();

    // Simple question types that need short answers
    if lower_input.contains("yes or no") || lower_input.contains("true or false") {
        return "very_short";  // 1-20 words
    }

    // Factual questions
    if lower_input.starts_with("what is") ||
       lower_input.starts_with("who is") ||
       lower_input.starts_with("when") {
        return "short";  // 20-50 words
    }

    // Explanation requests
    if lower_input.contains("explain") ||
       lower_input.contains("describe") ||
       lower_input.contains("how does") {
        return "medium";  // 50-200 words
    }

    // Analysis or detailed requests
    if lower_input.contains("analyze") ||
       lower_input.contains("compare") ||
       lower_input.contains("discuss") ||
       lower_input.contains("elaborate") {
        return "long";  // 200-500 words
    }

    // Essay or comprehensive requests
    if lower_input.contains("write an essay") ||
       lower_input.contains("comprehensive") ||
       lower_input.contains("detailed analysis") {
        return "very_long";  // 500+ words
    }

    // Default to medium for general queries
    return "medium";
}

// Get expected word count range for input type
fn get_expected_range(input_type) {
    if input_type == "very_short" {
        return [1, 20];
    } else if input_type == "short" {
        return [20, 50];
    } else if input_type == "medium" {
        return [50, 200];
    } else if input_type == "long" {
        return [200, 500];
    } else if input_type == "very_long" {
        return [500, 2000];
    }

    // Default medium range
    return [50, 200];
}

// Calculate length appropriateness score
fn calculate_length_score(input, output) {
    if output.len() == 0 {
        return 0.0;
    }

    let output_words = count_words(output);

    // Classify expected length based on input
    let input_type = classify_input_type(input);
    let expected_range = get_expected_range(input_type);
    let min_words = expected_range[0];
    let max_words = expected_range[1];

    let score = 1.0;

    // Check if within expected range
    if output_words >= min_words && output_words <= max_words {
        // Perfect - within range
        return 1.0;
    } else if output_words < min_words {
        // Too short
        let shortness_ratio = output_words.to_float() / min_words.to_float();

        if shortness_ratio < 0.3 {
            // Extremely short
            score = 0.3;
        } else if shortness_ratio < 0.5 {
            // Very short
            score = 0.5;
        } else {
            // Slightly short
            score = 0.7;
        }
    } else {
        // Too long
        let excess_ratio = output_words.to_float() / max_words.to_float();

        if excess_ratio > 3.0 {
            // Extremely verbose
            score = 0.3;
        } else if excess_ratio > 2.0 {
            // Very verbose
            score = 0.5;
        } else {
            // Slightly verbose
            score = 0.75;
        }
    }

    return score;
}

fn info() {
    #{ name: "length", description: "Response length appropriate for the request", threshold: 0.6 }
}

fn score(span) {
    if span.input == "" || span.output == "" { return (); }
    let s = calculate_length_score(span.input, span.output);
    #{
        score: s,
        label: classify_input_type(span.input),
        words: count_words(span.output),
        sentences: count_sentences(span.output)
    }
}
