import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, expect, it, vi } from "vitest";
import * as auth from "../api/auth";
import { ApiError } from "../api/client";
import { Login } from "./Login";

const nav = vi.fn();
vi.mock("react-router-dom", () => ({ useNavigate: () => nav }));

afterEach(() => vi.restoreAllMocks());

it("registers with a code, which signs in, and shows what the server refuses", async () => {
  const login = vi.spyOn(auth, "login");
  const register = vi.spyOn(auth, "register").mockRejectedValueOnce(
    new ApiError(400, "Check the highlighted fields.", { fields: { password: ["This password is too common."] } }),
  );
  render(<Login />);
  await userEvent.click(screen.getByRole("button", { name: "Create one" }));
  await userEvent.type(screen.getByLabelText("Setup or invite code"), "c0de");
  await userEvent.type(screen.getByLabelText("Email"), "a@example.com");
  await userEvent.type(screen.getByLabelText("Password"), "long enough 1");
  await userEvent.click(screen.getByRole("button", { name: "Create account" }));
  expect(await screen.findByRole("alert")).toHaveTextContent(
    "Check the highlighted fields. This password is too common.",
  );
  expect(nav).not.toHaveBeenCalled();

  register.mockResolvedValue({ id: "u1", tenantId: "t1", email: "a@example.com", isAdmin: true });
  await userEvent.click(screen.getByRole("button", { name: "Create account" }));
  expect(register).toHaveBeenLastCalledWith({
    code: "c0de", email: "a@example.com", password: "long enough 1", organizationName: "",
  });
  expect(login).not.toHaveBeenCalled();
  expect(nav).toHaveBeenCalledWith("/", { replace: true });
});
