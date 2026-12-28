// The Hugging Face token. The server never sends it back; we only see who it belongs to.

import { api } from "../lib/api.ts";
import type { Token } from "../lib/types.ts";

const URL = "/api/settings/token";

class TokenState {
  current = $state.raw<Token | null>(null);

  async load() {
    try {
      this.current = await api.get<Token>(URL);
    } catch {
      this.current = null;
    }
  }

  /** Returns the account it belongs to. */
  async save(token: string) {
    const { user } = await api.put<{ user: string }>(URL, { token });
    await this.load();
    return user;
  }

  async remove() {
    await api.delete(URL);
    await this.load();
  }
}

export const token = new TokenState();
