// Relevance: does the response address the request?
//
// Ported from an earlier Goodput project's eval_relevance plugin: the
// heuristics are unchanged (string trims, replaces and index_of fixed to
// Rhai's semantics); the hook is replaced by `score(span)`.
// `score` returns () when the span has nothing to score.

// Helper function to extract keywords from text
fn extract_keywords(text) {
    // Common stop words to filter out
    let stop_words = [
        "the", "is", "at", "which", "on", "a", "an", "and", "or", "but",
        "in", "with", "to", "for", "of", "as", "by", "from", "up", "about",
        "into", "through", "during", "before", "after", "above", "below",
        "between", "under", "again", "further", "then", "once", "here", "there",
        "when", "where", "why", "how", "all", "both", "each", "few", "more",
        "most", "other", "some", "such", "no", "nor", "not", "only", "own",
        "same", "so", "than", "too", "very", "can", "will", "just", "should",
        "now", "i", "you", "he", "she", "it", "we", "they", "them", "their",
        "what", "which", "who", "whom", "this", "that", "am", "are", "was",
        "were", "be", "been", "being", "have", "has", "had", "do", "does", "did"
    ];

    let lower_text = text.to_lower();
    let keywords = [];

    // Simple word extraction (split by spaces and punctuation)
    let words = lower_text.split(" ");

    for word in words {
        // Clean word from punctuation
        // Rhai strings trim and replace in place
        let clean_word = word;
        clean_word.trim();
        clean_word.replace(".", "");
        clean_word.replace(",", "");
        clean_word.replace("!", "");
        clean_word.replace("?", "");
        clean_word.replace(";", "");
        clean_word.replace(":", "");
        clean_word.replace("\"", "");
        clean_word.replace("'", "");

        // Only include words longer than 3 characters and not stop words
        if clean_word.len() > 3 {
            let is_stop_word = false;
            for stop_word in stop_words {
                if clean_word == stop_word {
                    is_stop_word = true;
                    break;
                }
            }

            if !is_stop_word && !keywords.contains(clean_word) {
                keywords.push(clean_word);
            }
        }
    }

    return keywords;
}

// Calculate keyword overlap between input and output
fn calculate_keyword_overlap(input_keywords, output_keywords) {
    if input_keywords.len() == 0 {
        return 0.0;
    }

    let matched = 0;

    for input_kw in input_keywords {
        for output_kw in output_keywords {
            if input_kw == output_kw {
                matched += 1;
                break;
            }
        }
    }

    return matched.to_float() / input_keywords.len().to_float();
}

// Check if output addresses the input question/request
fn addresses_input(input, output) {
    let lower_input = input.to_lower();
    let lower_output = output.to_lower();

    // Question indicators in input
    let question_words = ["how", "what", "when", "where", "why", "who", "which", "can", "does", "is"];
    let has_question = false;

    for qword in question_words {
        if lower_input.contains(qword) {
            has_question = true;
            break;
        }
    }

    if has_question {
        // Check if output provides an answer (not just echoing the question)
        // Look for answer indicators
        let answer_indicators = ["because", "due to", "result", "means", "indicates", "answer"];

        for indicator in answer_indicators {
            if lower_output.contains(indicator) {
                return true;
            }
        }

        // If no explicit indicators, check if output is substantive (longer than input)
        if output.len() > input.len() * 0.5 {
            return true;
        }

        return false;
    }

    // For non-questions, check if output expands on the input
    return output.len() > 10;
}

// Calculate relevance score
fn calculate_relevance_score(input, output) {
    if input.len() == 0 || output.len() == 0 {
        return 0.0;
    }

    let score = 0.0;

    // Component 1: Keyword overlap (40% weight)
    let input_keywords = extract_keywords(input);
    let output_keywords = extract_keywords(output);
    let keyword_overlap = calculate_keyword_overlap(input_keywords, output_keywords);
    score += keyword_overlap * 0.4;

    // Component 2: Addresses input (30% weight)
    if addresses_input(input, output) {
        score += 0.3;
    }

    // Component 3: Appropriate response length (30% weight)
    let length_ratio = output.len().to_float() / input.len().to_float();
    if length_ratio >= 0.5 && length_ratio <= 20.0 {
        // Good response length (between 0.5x and 20x input length)
        score += 0.3;
    } else if length_ratio > 20.0 {
        // Too verbose
        score += 0.15;
    } else {
        // Too short
        score += 0.1;
    }

    // Ensure score is between 0 and 1
    if score > 1.0 {
        score = 1.0;
    }

    return score;
}

fn info() {
    #{ name: "relevance", description: "Keyword overlap and whether the response addresses the request", threshold: 0.6 }
}

fn score(span) {
    if span.input == "" || span.output == "" { return (); }
    let input_keywords = extract_keywords(span.input);
    let output_keywords = extract_keywords(span.output);
    #{
        score: calculate_relevance_score(span.input, span.output),
        keyword_overlap: calculate_keyword_overlap(input_keywords, output_keywords),
        addresses_input: addresses_input(span.input, span.output)
    }
}
