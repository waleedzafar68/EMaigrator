import "@testing-library/jest-dom/vitest";
import * as matchers from "vitest-axe/matchers";
import { expect } from "vitest";
import { FakeEventSource } from "./src/test/fakeEventSource";

expect.extend(matchers);

// jsdom has no canvas and says so at every call. axe asks for one to find icon fonts.
if (typeof HTMLCanvasElement !== "undefined") HTMLCanvasElement.prototype.getContext = () => null;

// Every browser has one, jsdom has none. An `afterEach` can take the one of `fakeEventSource` away before the page goes, and a stream that opens then
// would throw and leave its listener on the document for the next test.
globalThis.EventSource ??= FakeEventSource as unknown as typeof EventSource;

// jsdom has no layout, so it has no way to scroll to an element.
if (typeof HTMLElement !== "undefined") HTMLElement.prototype.scrollIntoView = () => {};
