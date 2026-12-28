/** Where a download was, and how fast it's going. */
export interface Sample {
  bytes: number;
  time: number;
  /** Bytes per second; 0 until known. */
  rate: number;
}

/** Bytes land on disk in bursts, so the rate is smoothed between polls. */
export function smoothRate(previous: Sample | undefined, bytes: number, time: number): Sample {
  if (!previous || bytes < previous.bytes) return { bytes, time, rate: 0 };
  if (bytes === previous.bytes || time <= previous.time) return previous;
  const instant = (bytes - previous.bytes) / ((time - previous.time) / 1000);
  return { bytes, time, rate: previous.rate ? previous.rate * 0.6 + instant * 0.4 : instant };
}
