import { useState } from "react";
import { Check, Droplets, Layers, Palette, Plus, Zap } from "lucide-react";
import { Button } from "@/components/ui/Button";
import { SettingRange } from "./SettingRange";
import { themeBackgroundColors, useSettingsStore, type BackgroundMode } from "@/store/settingsStore";

const modes: { id: BackgroundMode; icon: typeof Droplets; description: string }[] = [
  { id: "fluid", icon: Droplets, description: "Moving fields of color." },
  { id: "glow", icon: Zap, description: "Soft, steady color." },
  { id: "custom", icon: Palette, description: "Use your chosen colors." },
  { id: "plain", icon: Layers, description: "No ambient color." },
];

export function BackgroundStudio() {
  const ambient = useSettingsStore((s) => s.ambientGlow);
  const mode = useSettingsStore((s) => s.backgroundMode);
  const colors = useSettingsStore((s) => themeBackgroundColors(s.backgroundColors));
  const brightness = useSettingsStore((s) => s.backgroundBrightness);
  const speed = useSettingsStore((s) => s.backgroundSpeed);
  const filmGrain = useSettingsStore((s) => s.filmGrain);
  const vignette = useSettingsStore((s) => s.vignette);
  const saturation = useSettingsStore((s) => s.saturation);
  const hueShift = useSettingsStore((s) => s.hueShift);
  const savedLooks = useSettingsStore((s) => s.savedLooks);
  const setPreference = useSettingsStore((s) => s.setPreference);
  const saveCurrentLook = useSettingsStore((s) => s.saveCurrentLook);
  const applyLook = useSettingsStore((s) => s.applyLook);
  const [lookName, setLookName] = useState("");

  const updateColor = (index: number, value: string) => {
    const next = [...colors] as [string, string, string];
    next[index] = value;
    setPreference("backgroundColors", next);
  };

  const range = (label: string, value: number, key: "backgroundBrightness" | "backgroundSpeed" | "filmGrain" | "vignette" | "saturation" | "hueShift") => (
    <div className="settings-row">
      <span className="settings-label">{label}</span>
      <SettingRange label={label} value={value} onChange={(v) => setPreference(key, v)} />
    </div>
  );

  return (
    <>
      <section>
        <h3 className="mb-3">Background</h3>
        <div className="settings-modes">
          {modes.map(({ id, icon: Icon, description }) => (
            <button key={id} type="button" aria-pressed={mode === id} onClick={() => setPreference("backgroundMode", id)}>
              <span className="settings-sample" style={{ background: id === "plain" ? "var(--color-app)" :
                `radial-gradient(ellipse at 70% 80%, ${colors[2]}, transparent 65%), radial-gradient(ellipse at 25% 35%, ${colors[0]}, ${colors[1]})` }} />
              <span className="flex items-center gap-2 font-medium">
                <Icon size={16} aria-hidden="true" />{id[0].toUpperCase() + id.slice(1)}
                {mode === id && <Check size={16} className="ml-auto text-accent" aria-hidden="true" />}
              </span>
              <span className="settings-detail">{description}</span>
            </button>
          ))}
        </div>
        {!ambient && mode !== "plain" && <p className="settings-detail" role="status">Turn on Ambient glow in Appearance to see your background.</p>}
      </section>
      <section className="settings-card">
        <h3>Background settings</h3>
        {mode !== "plain" && <div className="settings-row">
          <span className="settings-label">Custom colors</span>
          <div className="settings-actions">
            {colors.map((color, index) => (
              <label key={index} className="settings-color">
                <input type="color" value={color} onChange={(event) => updateColor(index, event.target.value)} />
                Color {index + 1}
              </label>
            ))}
          </div>
        </div>}
        {range("Motion speed", speed, "backgroundSpeed")}
        {range("Brightness", brightness, "backgroundBrightness")}
      </section>
      <section className="settings-card">
        <h3>Effects</h3>
        {range("Film grain", filmGrain, "filmGrain")}
        {range("Vignette", vignette, "vignette")}
        {range("Saturation", saturation, "saturation")}
        {range("Hue shift", hueShift, "hueShift")}
      </section>
      <section className="settings-card">
        <h3>My looks</h3>
        {savedLooks.length > 0 && <div className="settings-actions mt-3">
          {savedLooks.map((look, index) => <Button key={index} onClick={() => applyLook(index)}>{look.name}</Button>)}
        </div>}
        <form className="settings-actions mt-3" onSubmit={(event) => {
          event.preventDefault();
          const name = lookName.trim();
          if (!name) return;
          saveCurrentLook(name);
          setLookName("");
        }}>
          <input value={lookName} onChange={(event) => setLookName(event.target.value)} maxLength={32}
            placeholder="Name this look" aria-label="Look name" name="look" autoComplete="off" className="flex-1" />
          <Button type="submit" variant="primary" disabled={!lookName.trim()}><Plus size={16} />Save this look</Button>
        </form>
      </section>
    </>
  );
}
