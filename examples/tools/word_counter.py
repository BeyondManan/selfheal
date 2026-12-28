def word_counter(text: str) -> dict:
    """Return word and character counts for text."""
    words = text.split()
    return {"words": len(words), "chars": len(text)}
