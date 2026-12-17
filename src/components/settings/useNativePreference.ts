import { useCallback, useEffect, useRef, useState } from "react";
import { errorMessage } from "@/services/libraryApi";

export function useNativePreference<T>(load: () => Promise<T>) {
  const [value, setValue] = useState<T | null>(null);
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const busy = useRef(false);

  const reload = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      setValue(await load());
    } catch (error) {
      setError(errorMessage(error));
    } finally {
      setLoading(false);
    }
  }, [load]);

  useEffect(() => { void reload(); }, [reload]);

  const save = async (job: (current: T) => Promise<T>) => {
    if (busy.current || value == null) return;
    busy.current = true;
    setSaving(true);
    setError(null);
    try {
      setValue(await job(value));
    } catch (error) {
      setError(errorMessage(error));
    } finally {
      busy.current = false;
      setSaving(false);
    }
  };

  return { value, loading, saving, error, reload, save };
}
