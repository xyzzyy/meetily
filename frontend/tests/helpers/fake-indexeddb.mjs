/**
 * In-memory database with the IndexedDB behavior that the recovery store needs:
 * writes are visible to others only after the commit, a transaction commits by
 * itself when it has no more requests, and an abort discards its writes.
 *
 * Push onto `faults` to change the next readwrite transaction:
 * 'abort-commit' aborts after all requests succeed, 'fail-request' fails the
 * first request, and a promise holds the commit until it resolves.
 */
export function createFakeDatabase() {
  let committed = { meetings: new Map(), transcripts: new Map() };
  let nextId = 1;
  const faults = [];
  const stats = { active: 0, maxActive: 0, transactions: 0 };

  const matches = (range, value) =>
    range && typeof range === 'object' ? value < range.upper || (!range.open && value === range.upper) : value === range;

  const database = {
    transaction(_names, mode) {
      stats.transactions++;
      stats.maxActive = Math.max(stats.maxActive, ++stats.active);
      const fault = mode === 'readwrite' ? faults.shift() : undefined;
      const staged = { meetings: new Map(committed.meetings), transcripts: new Map(committed.transcripts) };
      let pending = 0;
      let done = false;
      const transaction = {
        error: null,
        abort() {
          if (done) throw new Error('InvalidStateError');
          done = true;
          stats.active--;
          queueMicrotask(() => transaction.onabort?.());
        },
        objectStore: name => {
          const rows = staged[name];
          const key = name === 'meetings' ? 'meetingId' : 'id';
          const find = (field, range) => [...rows.values()].filter(row => matches(range, row[field]));
          return {
            add: value => {
              const row = structuredClone(value); // Throws at once for a value that cannot be cloned.
              return request(() => {
                row[key] ??= nextId++;
                rows.set(row[key], row);
                return row[key];
              });
            },
            put: value => {
              const row = structuredClone(value);
              return request(() => { rows.set(row[key], row); });
            },
            get: id => request(() => structuredClone(rows.get(id))),
            getAll: () => request(() => structuredClone([...rows.values()])),
            delete: id => request(() => { rows.delete(id); }),
            index: field => ({
              getAll: range => request(() => structuredClone(find(field, range))),
              getAllKeys: range => request(() => find(field, range).map(row => row[key])),
            }),
          };
        },
      };
      const maybeCommit = async () => {
        if (pending > 0 || done) return;
        if (fault instanceof Promise) await fault;
        if (pending > 0 || done) return;
        if (fault === 'abort-commit') {
          transaction.error = new Error('QuotaExceededError');
          transaction.abort();
          return;
        }
        done = true;
        stats.active--;
        if (mode === 'readwrite') committed = staged;
        transaction.oncomplete?.();
      };
      let first = true;
      const request = run => {
        if (done) throw new Error('TransactionInactiveError');
        const result = {};
        const fails = first && fault === 'fail-request';
        first = false;
        pending++;
        // One task for each request, as in a browser: promise callbacks run between them.
        setTimeout(() => {
          if (done) {
            result.error = new Error('AbortError');
            result.onerror?.();
            return;
          }
          pending--;
          if (fails) {
            transaction.error = result.error = new Error('request failed');
            result.onerror?.();
            if (!done) transaction.abort();
            return;
          }
          result.result = run();
          result.onsuccess?.();
          setTimeout(maybeCommit, 0);
        }, 0);
        return result;
      };
      setTimeout(maybeCommit, 0);
      return transaction;
    },
  };

  return {
    database, faults, stats,
    get meetings() { return committed.meetings; },
    get transcripts() { return committed.transcripts; },
  };
}
