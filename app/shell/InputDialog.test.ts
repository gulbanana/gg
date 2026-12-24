import { describe, it, expect } from "vitest";
import { render } from "@testing-library/svelte";
import InputDialog from "./InputDialog.svelte";
import type { InputResponse } from "../messages/InputResponse";

describe("InputDialog", () => {
    it("displays and answers a multi-line prompt", () => {
        let label =
            "The authenticity of host 'example.com (192.0.2.1)' can't be established.\n" +
            "ED25519 key fingerprint is: SHA256:/H/kQL5s9hXbjqgQv4ZKfwAwuYUvRSJkTR+KojfXr6g\n" +
            "This key is not known by any other names.\n" +
            "Are you sure you want to continue connecting (yes/no/[fingerprint])?";
        let key = `origin: ${label}`;
        let response: InputResponse | null = null;
        let { container } = render(InputDialog, {
            props: { title: "Git Authentication: origin", detail: "", fields: [{ key, label, choices: [] }] },
            events: { response: (event: CustomEvent<InputResponse | null>) => (response = event.detail) },
        });

        // innerText reflects css, so this fails if the lines are collapsed
        expect(container.querySelector("label")!.innerText).toBe(label);

        container.querySelector("input")!.value = "yes";
        document.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter" }));
        expect(response).toEqual({ fields: { [key]: "yes" } });
    });

    it("masks passwords whatever the remote is called", () => {
        let label = "Password for 'https://user@example.com':";
        for (let remote of ["origin", "repository", "destination"]) {
            let { container, unmount } = render(InputDialog, {
                props: {
                    title: `Git Authentication: ${remote}`,
                    detail: "",
                    fields: [{ key: `${remote}: ${label}`, label, choices: [] }],
                },
            });

            expect(container.querySelector("input")!.type).toBe("password");
            unmount();
        }
    });
});
