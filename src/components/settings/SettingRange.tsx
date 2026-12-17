type RangeProps = {
  label: string;
  value: number;
  onChange: (value: number) => void;
  min?: number;
  max?: number;
  step?: number;
  display?: string;
};

export function SettingRange({ label, value, onChange, min = 0, max = 100, step = 1, display = `${value}%` }: RangeProps) {
  return (
    <div className="settings-range">
      <input className="transport-slider" type="range"
        style={{ "--meter": `${(value - min) / (max - min) * 100}%` } as React.CSSProperties}
        aria-label={label} aria-valuetext={display} min={min} max={max} step={step}
        value={value} onChange={(event) => onChange(event.currentTarget.valueAsNumber)} />
      <span aria-hidden="true">{display}</span>
    </div>
  );
}
