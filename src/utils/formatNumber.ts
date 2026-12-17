import { useSettingsStore } from "@/store/settingsStore";

export function formatNumber(value: number, options?: Intl.NumberFormatOptions, decimal = useSettingsStore.getState().decimalMark) {
  const format = new Intl.NumberFormat(undefined, options);
  return decimal === "system" ? format.format(value)
    : format.formatToParts(value).map(({ type, value }) =>
      type === "decimal" ? decimal === "comma" ? "," : "." :
      type === "group" ? decimal === "comma" ? "." : "," : value,
    ).join("");
}
