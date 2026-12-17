import { useSettingsStore } from "@/store/settingsStore";

export function startInterfaceSounds(): () => void {
  let audio: AudioContext | undefined;
  const onClick = (event: MouseEvent) => {
    if (!useSettingsStore.getState().interfaceSounds || !(event.target instanceof Element)) return;
    if (!event.target.closest('button:not(:disabled), a[href], select:not(:disabled)')) return;
    audio ??= new AudioContext();
    const tone = audio.createOscillator();
    const gain = audio.createGain();
    const start = audio.currentTime;
    tone.frequency.value = 620;
    gain.gain.setValueAtTime(0.018, start);
    gain.gain.exponentialRampToValueAtTime(0.0001, start + 0.045);
    tone.connect(gain).connect(audio.destination);
    tone.start(start);
    tone.stop(start + 0.05);
  };
  document.addEventListener("click", onClick);
  return () => {
    document.removeEventListener("click", onClick);
    if (audio) void audio.close();
  };
}
