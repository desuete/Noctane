export function NoctaneMark({ className }: { className?: string }) {
  return (
    <svg className={className} viewBox="0 0 42 36" fill="none" aria-hidden="true">
      <path d="M5 24C11 9 18 7 22 17s9 10 15-6" stroke="currentColor" strokeWidth="2.8" strokeLinecap="round" />
      <circle cx="5" cy="24" r="2.7" fill="var(--color-accent-strong)" />
      <circle cx="37" cy="11" r="2.7" fill="var(--color-accent-strong)" />
    </svg>
  );
}
