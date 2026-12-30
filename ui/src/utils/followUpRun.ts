/**
 * Queues one more run behind a run that is already in flight.
 *
 * A fetch that started before a change cannot be trusted to contain it, so joining that fetch after
 * making the change would show stale data with nothing left to correct it. Callers that arrive while
 * a run is in flight share a single follow-up run that starts once it settles.
 */
export function createFollowUpRun<O, R>(
  run: (options: O) => Promise<R>,
  merge: (queued: O, incoming: O) => O
): (inFlight: Promise<unknown>, options: O) => Promise<R> {
  let queued: { options: O; promise: Promise<R> } | null = null;

  return (inFlight, options) => {
    if (queued) {
      queued.options = merge(queued.options, options);
      return queued.promise;
    }
    const start = (): Promise<R> => {
      const next = entry.options;
      queued = null;
      return run(next);
    };
    const entry = { options, promise: inFlight.then(start, start) };
    queued = entry;
    return entry.promise;
  };
}
