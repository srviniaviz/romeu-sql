export function formatBytes(bytes: number | null) {
  if (bytes === null) return "-";
  const units = ["B", "KB", "MB", "GB", "TB"];
  let value = bytes;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit += 1;
  }
  return `${value.toFixed(value >= 10 || unit === 0 ? 0 : 1)} ${units[unit]}`;
}

/** What PostgreSQL shows in place of a query this user may not read. */
export const HIDDEN_QUERY = "<insufficient privilege>";

export function formatDuration(ms: number, language: string) {
  const number = new Intl.NumberFormat(language, { maximumFractionDigits: ms < 1 ? 3 : 1 });
  if (ms < 1000) return `${number.format(ms)} ms`;
  if (ms < 60_000) return `${number.format(ms / 1000)} s`;
  if (ms < 3_600_000) return `${number.format(ms / 60_000)} min`;
  return `${number.format(ms / 3_600_000)} h`;
}

export function formatCount(value: number | null) {
  if (value === null) return "-";
  return new Intl.NumberFormat().format(value);
}
