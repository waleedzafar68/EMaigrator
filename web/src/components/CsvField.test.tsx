import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import { CsvField } from "./CsvField";

it("keeps the file that was chosen last, also when an earlier one is read later", async () => {
  const onFile = vi.fn<(file: File | null) => void>();
  render(<CsvField hasPasswords hint="" onFile={onFile} />);
  const [first, second] = ["first.csv", "second.csv"].map((name) => new File([name], name, { type: "text/csv" }));
  let end: (content: ArrayBuffer) => void = () => {};
  first.arrayBuffer = () => new Promise((resolve) => { end = resolve; });
  await userEvent.upload(screen.getByLabelText("CSV file"), first);
  await userEvent.upload(screen.getByLabelText("CSV file"), second);
  await waitFor(() => expect(onFile.mock.lastCall![0]?.name).toBe("second.csv"));
  end(new ArrayBuffer(1));
  await new Promise((done) => setTimeout(done));
  expect(onFile.mock.lastCall![0]?.name).toBe("second.csv");
});

it("gives no file any more when it has gone", async () => {
  const onFile = vi.fn<(file: File | null) => void>();
  const { unmount } = render(<CsvField hasPasswords hint="" onFile={onFile} />);
  const file = new File(["x"], "pairs.csv", { type: "text/csv" });
  let end: (content: ArrayBuffer) => void = () => {};
  file.arrayBuffer = () => new Promise((resolve) => { end = resolve; });
  await userEvent.upload(screen.getByLabelText("CSV file"), file);
  unmount();
  end(new ArrayBuffer(1));
  await new Promise((done) => setTimeout(done));
  expect(onFile.mock.calls.flat().filter(Boolean)).toEqual([]);
});
