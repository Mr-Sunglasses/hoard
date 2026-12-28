// Talking to the Hoard backend (see docs/API.md).

async function request<T>(method: string, path: string, body?: unknown): Promise<T> {
  let response: Response;
  try {
    response = await fetch(path, {
      method,
      headers: {
        "Content-Type": "application/json",
        // Required by the server on every changing request (cross-site protection).
        "X-Requested-With": "hoard",
      },
      body: body === undefined ? undefined : JSON.stringify(body),
    });
  } catch {
    throw new Error("Can't reach Hoard. Is the server running?");
  }
  const data = await response.json().catch(() => ({}));
  if (!response.ok) throw new Error(data.detail || response.statusText || `Error ${response.status}`);
  return data;
}

export const api = {
  get: <T>(path: string) => request<T>("GET", path),
  post: <T>(path: string, body?: unknown) => request<T>("POST", path, body),
  put: <T>(path: string, body: unknown) => request<T>("PUT", path, body),
  delete: <T>(path: string) => request<T>("DELETE", path),
};

/** Build "/path?a=1&b=2", skipping empty values. */
export function withQuery(path: string, params: Record<string, string | number>) {
  const filled = Object.entries(params).filter(([, value]) => value !== "");
  return `${path}?${new URLSearchParams(filled.map(([key, value]) => [key, String(value)]))}`;
}

export const errorText = (error: unknown) => (error instanceof Error ? error.message : String(error));

/** localStorage that never throws (private mode, blocked storage). */
export const storage = {
  get(key: string) { try { return localStorage.getItem(key); } catch { return null; } },
  set(key: string, value: string) { try { localStorage.setItem(key, value); } catch { /* not remembered */ } },
};
