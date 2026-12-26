/** `text` says in words what `value` is about: "5 of 20 messages". */
export function ProgressBar({ value, text }: { value: number; text: string }) {
  return (
    <div role="progressbar" aria-label="Progress" aria-valuenow={value} aria-valuemin={0} aria-valuemax={100} aria-valuetext={`${text}, ${value} percent`}
      className="h-2 w-full overflow-hidden rounded-full bg-surface-2">
      <div className="h-full bg-accent transition-[width] duration-200" style={{ width: `${value}%` }} />
    </div>
  );
}
