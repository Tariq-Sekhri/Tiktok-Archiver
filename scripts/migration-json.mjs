// Preserve i64 TikTok IDs while editing path fields in copied queue state.
export function parseStateJson(text) {
  return JSON.parse(text, (key, value, context) =>
    typeof value === "number" && !Number.isSafeInteger(value)
      ? JSON.rawJSON(context.source)
      : value,
  );
}
