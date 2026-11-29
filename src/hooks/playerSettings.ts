export const RATES = [0.75, 1, 1.25, 1.5, 2, 2.5, 3, 4, 5] as const;
export const RATE_KEY = "viewman.playbackRate";
export const VOLUME_KEY = "viewman.volume";

export function loadRate(): number {
  const saved = Number(localStorage.getItem(RATE_KEY));
  return (RATES as readonly number[]).includes(saved) ? saved : 1;
}

export function loadVolume(): number {
  const stored = localStorage.getItem(VOLUME_KEY);
  if (stored === null) return 1;
  const saved = Number(stored);
  return Number.isFinite(saved) && saved >= 0 && saved <= 1 ? saved : 1;
}
