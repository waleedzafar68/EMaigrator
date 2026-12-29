import { describe, expect, it } from "vitest";
import { ApiError } from "../../api/client";
import { errorAlertProps } from "./fromApiError";

describe("errorAlertProps", () => {
  it("maps an ApiError to message, fields, code and trace id", () => {
    const fields = { password: ["Too short."] };
    const e = new ApiError(400, "Check the highlighted fields.", { code: "VALIDATION_FAILED", traceId: "4f9c21a8", fields });
    expect(errorAlertProps(e)).toEqual({
      message: "Check the highlighted fields.", fields, technicalDetail: "VALIDATION_FAILED", traceId: "4f9c21a8",
    });
  });
  it("falls back to a generic message for unknown errors", () => {
    const props = errorAlertProps(new Error("boom"));
    expect(props.message).toMatch(/something went wrong/i);
    expect(props.technicalDetail).toBeNull();
  });
});
