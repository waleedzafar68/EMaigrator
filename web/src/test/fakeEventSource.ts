import { vi } from "vitest";
import type { StreamEvents } from "../api/types";

/** Like the one of a browser: after `close()` nothing arrives any more. */
export class FakeEventSource extends EventTarget {
  static readonly CONNECTING = 0;
  static readonly OPEN = 1;
  static readonly CLOSED = 2;
  readyState = FakeEventSource.CONNECTING;

  constructor(readonly url: string) {
    super();
  }

  close() {
    this.readyState = FakeEventSource.CLOSED;
  }

  send<K extends keyof StreamEvents>(name: K, data: StreamEvents[K]) {
    this.sendText(name, JSON.stringify(data));
  }

  sendText(name: string, data: string) {
    if (this.readyState === FakeEventSource.CLOSED) return;
    this.readyState = FakeEventSource.OPEN;
    this.dispatchEvent(new MessageEvent(name, { data }));
  }

  /** CONNECTING: the browser tries again by itself. CLOSED: it has given up. */
  fail(readyState: number) {
    if (this.readyState === FakeEventSource.CLOSED) return;
    this.readyState = readyState;
    this.dispatchEvent(new Event("error"));
  }
}

/** Replaces `EventSource` until `vi.unstubAllGlobals()`. The list has every stream that the page opens, oldest first. */
export function fakeEventSource(): FakeEventSource[] {
  const opened: FakeEventSource[] = [];
  vi.stubGlobal(
    "EventSource",
    class extends FakeEventSource {
      constructor(url: string) {
        super(url);
        opened.push(this);
      }
    },
  );
  return opened;
}
