// Serialize persistence while rendering every pending edit immediately.
export class OptimisticSettings<T> {
  private base?: T;
  private pending: ((value: T) => T)[] = [];
  private queue = Promise.resolve();
  private revision = 0;
  private read = 0;

  constructor(private publish: (value: T) => void) {}

  private emit() {
    if (this.base) this.publish(this.pending.reduce<T>((value, patch) => patch(value), this.base));
  }

  async refresh(load: () => Promise<T>) {
    const revision = this.revision;
    const read = ++this.read;
    const value = await load();
    // A read started before a save completed must not undo that save.
    if (revision !== this.revision || read !== this.read) return;
    this.base = value;
    this.emit();
  }

  save(patch: (value: T) => T, persist: (value: T) => Promise<unknown>) {
    this.pending.push(patch);
    this.revision++;
    this.emit();
    const result = this.queue.then(async () => {
      try {
        if (!this.base) throw new Error("Settings are not loaded yet.");
        const next = patch(this.base);
        await persist(next);
        this.base = next;
      } finally {
        this.pending = this.pending.filter((entry) => entry !== patch);
        this.revision++;
        this.emit();
      }
    });
    this.queue = result.catch(() => {});
    return result;
  }
}

export function changedFields<T extends object>(before: T, after: T): Partial<T> {
  return Object.fromEntries(Object.keys(after)
    .filter((key) => JSON.stringify(before[key as keyof T]) !== JSON.stringify(after[key as keyof T]))
    .map((key) => [key, after[key as keyof T]])) as Partial<T>;
}
