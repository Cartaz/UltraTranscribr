"""Language policy of the meeting worker."""

# The CTC model is English-only. Other supported languages use Qwen's
# multilingual forced aligner, without feeding Italian words to English CTC.
ALIGNMENT_LANGUAGES = {
    "en": "English", "it": "Italian", "fr": "French", "de": "German",
    "es": "Spanish", "pt": "Portuguese", "ru": "Russian", "ja": "Japanese",
    "ko": "Korean", "zh": "Chinese",
}


def meeting_language(value: str) -> str:
    language = str(value or "").strip().lower().split("-")[0]
    if language not in ALIGNMENT_LANGUAGES:
        raise ValueError("Scegli una lingua supportata per la riunione: "
                         + ", ".join(ALIGNMENT_LANGUAGES))
    return language
