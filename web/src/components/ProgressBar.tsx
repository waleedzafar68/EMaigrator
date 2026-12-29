/** `share` and `text` say in words what `percent` is about: "5 of 20 messages, 25%". */
export function ProgressBar({ percent, share, text }: { percent: number; share: string | null; text: string }) {
  return (
    <div role="progressbar" aria-label="Progress" aria-valuenow={percent} aria-valuemin={0} aria-valuemax={100} aria-valuetext={share ? `${text}, ${share}` : text}
      className="h-2.5 w-full overflow-hidden rounded-full border border-input bg-surface-2">
      <div className="h-full bg-accent transition-[width] duration-200" style={{ width: `${percent}%` }} />
    </div>
  );
}
