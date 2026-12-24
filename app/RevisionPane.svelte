<script lang="ts">
    import type { RevsResult } from "./messages/RevsResult";
    import { get } from "svelte/store";
    import {
        ignoreToggled,
        changeSelectEvent,
        descriptionDraft,
        dragOverWidget,
        descriptionHeights,
        repoConfigEvent,
    } from "./stores";
    import ChangeObject from "./objects/ChangeObject.svelte";
    import HunkObject from "./objects/HunkObject.svelte";
    import RevisionObject from "./objects/RevisionObject.svelte";
    import RevisionMutator from "./mutators/RevisionMutator";
    import ActionWidget from "./controls/ActionWidget.svelte";
    import Icon from "./controls/Icon.svelte";
    import IdSpan from "./controls/IdSpan.svelte";
    import Pane from "./shell/Pane.svelte";
    import ToggleWidget from "./controls/ToggleWidget.svelte";
    import Zone from "./objects/Zone.svelte";
    import { onEvent } from "./ipc";
    import { reflow } from "./reflow";
    import AuthorSpan from "./controls/AuthorSpan.svelte";
    import ListWidget, { type List } from "./controls/ListWidget.svelte";
    import SetSpan from "./controls/SetSpan.svelte";
    import type { RevChange } from "./messages/RevChange";
    import TimestampSpan from "./controls/TimestampSpan.svelte";
    import TimestampRangeSpan from "./controls/TimestampRangeSpan.svelte";

    export let revs: Extract<RevsResult, { type: "Detail" }>;

    const CONTEXT = 3;

    // headers are in descendant-first order
    $: singleton = revs.set.from.commit.hex == revs.set.to.commit.hex;
    $: newest = revs.headers[0];
    $: oldest = revs.headers[revs.headers.length - 1];
    $: newestImmutable = newest.is_immutable && !$ignoreToggled;
    $: oldestImmutable = oldest.is_immutable && !$ignoreToggled;

    $: mutator = new RevisionMutator(revs.headers, $ignoreToggled);

    // debounce for change detection
    $: changeKey = revs.headers.map((h) => `${h.id.change.hex}/${h.id.change.offset ?? ""}`).join(",");
    $: incomingDescription = trimNewlines(revs.headers[revs.headers.length - 1].description.lines.join("\n"));

    // editable description for single-revision mode, stored for the current chid
    let editableDescription = "";
    let baselineDescription = "";
    let lastChangeKey: string | null = null;
    $: {
        if (changeKey !== lastChangeKey) {
            let draft = get(descriptionDraft); // $ would reenter when saving
            editableDescription = draft?.changeKey === changeKey ? draft.text : incomingDescription;
        } else if (
            incomingDescription !== baselineDescription && // editableDescription would interfere with typing
            trimNewlines(editableDescription) === baselineDescription
        ) {
            editableDescription = incomingDescription;
        }
        lastChangeKey = changeKey;
        baselineDescription = incomingDescription;
    }
    $: descriptionChanged = trimNewlines(editableDescription) !== baselineDescription;
    $: descriptionDraft.set(descriptionChanged ? { changeKey, text: editableDescription } : null);
    let resetAuthor = false;
    // the backend normalises leading and trailing newlines, so they don't count as edits
    function trimNewlines(text: string): string {
        return text.replace(/^\n+|\n+$/g, "");
    }
    function updateDescription() {
        mutator.onDescribe(editableDescription, resetAuthor);
    }

    $: repoPath = $repoConfigEvent.type === "Workspace" ? $repoConfigEvent.absolute_path : "";
    $: wrapWidth = $repoConfigEvent.type === "Workspace" ? $repoConfigEvent.description_wrap : 0;

    function reflowSelection(node: HTMLTextAreaElement) {
        let { value, selectionStart, selectionEnd } = node;

        // widen to whole lines; a selection that only touches a line's newline doesn't take in that line
        let end = value[selectionEnd - 1] === "\n" ? selectionEnd - 1 : selectionEnd;
        let start = value[selectionStart] === "\n" && selectionStart < end ? selectionStart + 1 : selectionStart;
        let lineStart = value.lastIndexOf("\n", start - 1) + 1;
        let lineEnd = value.indexOf("\n", end);
        if (lineEnd === -1) {
            lineEnd = value.length;
        }

        let text = reflow(value.slice(lineStart, lineEnd), wrapWidth);
        node.setSelectionRange(lineStart, lineEnd);
        // unlike assigning value, this keeps the edit undoable and fires input for bind:value
        document.execCommand("insertText", false, text);
        node.setSelectionRange(lineStart, lineStart + text.length);
    }

    function persistHeight(node: HTMLTextAreaElement, currentRepo: string) {
        let repo = currentRepo;
        if (repo && $descriptionHeights[repo]) {
            node.style.height = $descriptionHeights[repo];
        }

        let observer = new ResizeObserver(() => {
            if (node.style.height && repo) {
                descriptionHeights.update((h) => {
                    h[repo] = node.style.height;
                    return h;
                });
            }
        });

        observer.observe(node);

        return {
            update(newRepo: string) {
                repo = newRepo;
                node.style.height = (repo && $descriptionHeights[repo]) || "";
            },
            destroy() {
                observer.disconnect();
            }
        };
    }

    // grouped authors for range mode
    $: firstTimestamp = new Date(
        Math.min(...revs.headers.map((h) => new Date(h.author.timestamp).getTime())),
    ).toISOString();
    $: lastTimestamp = new Date(
        Math.max(...revs.headers.map((h) => new Date(h.author.timestamp).getTime())),
    ).toISOString();
    $: authors = [...new Map(revs.headers.map((h) => [h.author.email, h.author])).values()];

    // conflicts are excluded from line counts - their "hunk" is materialised markers, not a real diff
    $: diffStat = formatDiffStat(revs.changes, revs.changes.length + revs.conflicts.length);

    let syntheticChanges = revs.changes
        .concat(
            revs.conflicts.map((conflict) => ({
                kind: "None",
                path: conflict.path,
                has_conflict: true,
                hunks: [conflict.hunk],
            })),
        )
        .sort((a, b) => a.path.relative_path.localeCompare(b.path.relative_path));

    let unset = true;
    let selectedChange = $changeSelectEvent;
    for (let change of syntheticChanges) {
        if (selectedChange?.path?.repo_path === change.path.repo_path) {
            unset = false;
        }
    }
    if (unset) {
        changeSelectEvent.set(syntheticChanges[0]);
    }

    let list: List = {
        getSize() {
            return syntheticChanges.length;
        },
        getSelection() {
            let index =
                syntheticChanges.findIndex((row) => row.path.repo_path == $changeSelectEvent?.path.repo_path) ?? -1;
            return { from: index, to: index };
        },
        selectRow(row: number) {
            $changeSelectEvent = syntheticChanges[row];
        },
        extendSelection(row: number) {
            $changeSelectEvent = syntheticChanges[row];
        },
        editRow(row: number) {},
    };

    onEvent<string>("gg://menu/revision", (event) => mutator.handle(event));

    function minLines(change: RevChange): number {
        // let total = 0;
        // for (let hunk of change.hunks) {
        //     total += Math.min(hunk.lines.lines.length, CONTEXT * 2 + 1) + 1;
        // }
        // return total;
        let max = 0;
        for (let hunk of change.hunks) {
            max = Math.max(hunk.lines.lines.length, max);
        }
        return Math.min(max, CONTEXT * 2 + 1);
    }

    function formatDiffStat(changes: RevChange[], fileCount: number): string {
        let insertions = 0;
        let deletions = 0;
        for (let change of changes) {
            for (let hunk of change.hunks) {
                for (let line of hunk.lines.lines) {
                    if (line.startsWith("+")) {
                        insertions++;
                    } else if (line.startsWith("-")) {
                        deletions++;
                    }
                }
            }
        }

        let parts = [`${fileCount} ${fileCount == 1 ? "file" : "files"} changed`];
        if (insertions > 0) {
            parts.push(`${insertions} ${insertions == 1 ? "insertion" : "insertions"}(+)`);
        }
        if (deletions > 0) {
            parts.push(`${deletions} ${deletions == 1 ? "deletion" : "deletions"}(-)`);
        }
        return parts.join(", ");
    }

    function lineColour(line: string): string | null {
        if (line.startsWith("+")) {
            return "add";
        } else if (line.startsWith("-")) {
            return "remove";
        } else {
            return null;
        }
    }
</script>

<Pane titlebar>
    <h2 slot="header" class="header">
        <span class="title">
            {#if singleton}
                <IdSpan selectable id={newest.id.change} /> | <IdSpan selectable id={newest.id.commit} />
                {#if newest.is_working_copy}
                    | Working copy
                {/if}
            {:else}
                <SetSpan selectable set={revs.set} /> | {revs.headers.length} revisions
            {/if}
            {#if revs.headers.some((header) => header.is_immutable)}
                | Immutable
            {/if}
        </span>

        <div class="checkout-commands">
            {#if singleton}
                <ActionWidget
                    tip="make working copy"
                    onClick={mutator.onEdit}
                    disabled={newestImmutable || newest.is_working_copy}>
                    <Icon name="edit-2" /> Edit
                </ActionWidget>
            {/if}

            <ActionWidget tip="create a child" onClick={mutator.onNewChild}>
                <Icon name="edit" /> New
            </ActionWidget>
        </div>
    </h2>

    <div slot="body" class="body">
        {#if !singleton}
            <!-- prettier-ignore -->
            <div class="description-list">{#each revs.headers as header, i}{#if i > 0}<hr class="description-divider" />{/if}<div class="description-row">{header.description.lines.join("\n")}</div>{/each}</div>
        {:else}
            <textarea
                class="description"
                spellcheck="false"
                disabled={newestImmutable}
                bind:value={editableDescription}
                use:persistHeight={repoPath}
                style:--wrap="{wrapWidth}ch"
                on:dragenter={dragOverWidget}
                on:dragover={dragOverWidget}
                on:keydown={(ev) => {
                    if (descriptionChanged && ev.key === "Enter" && (ev.metaKey || ev.ctrlKey)) {
                        updateDescription();
                    } else if (
                        ev.altKey &&
                        !ev.shiftKey &&
                        !ev.metaKey &&
                        !ev.ctrlKey &&
                        ev.code === "KeyQ" &&
                        ev.currentTarget.selectionStart !== ev.currentTarget.selectionEnd
                    ) {
                        // code, not key: on macOS Alt+Q types "œ", which still works with nothing selected
                        ev.preventDefault();
                        reflowSelection(ev.currentTarget);
                    }
                }}></textarea>
        {/if}

        <div class="signature-commands">
            {#if singleton}
                <span>Author:</span>
                <AuthorSpan author={newest.author} />
                <TimestampSpan timestamp={newest.author.timestamp} />

                <ToggleWidget
                    safe
                    secondary
                    tip="reset author"
                    bind:checked={resetAuthor}
                    disabled={newestImmutable}
                    on="unlock"
                    off="lock" />
                <span></span>
                <ActionWidget
                    tip="set commit message"
                    onClick={() => mutator.onDescribe(editableDescription, resetAuthor)}
                    disabled={newestImmutable || !descriptionChanged}>
                    <Icon name="file-text" /> Describe
                </ActionWidget>
            {:else}
                {#if authors.length > 1}
                    <span>Authors:</span>
                {:else}
                    <span>Author:</span>
                {/if}
                <span>
                    {#each authors as author, ix}
                        <!-- prettier-ignore -->
                        <AuthorSpan {author} />{#if ix < authors.length - 1},&nbsp;
                        {/if}
                    {/each}
                </span>
                <TimestampRangeSpan from={firstTimestamp} to={lastTimestamp} />
            {/if}
        </div>

        {#if revs.parents.length > 0}
            <Zone operand={{ type: "Merge", header: oldest }} let:target>
                <div class="parents" class:target>
                    {#each revs.parents as parent}
                        <div class="parent">
                            <span>Parent:</span>
                            <RevisionObject header={parent} child={oldest} selected={false} noBookmarks />
                        </div>
                    {/each}
                </div>
            </Zone>
        {/if}

        {#if syntheticChanges.length > 0}
            <div class="move-commands">
                <span class="changes-label">Changes: <span class="stat">{diffStat}</span></span>

                <ActionWidget
                    tip="move all changes to parent"
                    onClick={mutator.onSquash}
                    disabled={oldestImmutable || oldest.parent_ids.length != 1}>
                    <Icon name="upload" /> Squash
                </ActionWidget>

                {#if singleton}
                    <ActionWidget
                        tip="copy all changes from parent"
                        onClick={mutator.onRestore}
                        disabled={newestImmutable || newest.parent_ids.length != 1}>
                        <Icon name="download" /> Restore
                    </ActionWidget>
                {/if}
            </div>

            <ListWidget {list} type="Change" descendant={$changeSelectEvent?.path.repo_path}>
                <div class="changes">
                    {#each syntheticChanges as change}
                        <!-- XXX implement, somehow, plural squash/restore -->
                        <ChangeObject
                            {change}
                            headers={revs.headers}
                            selected={$changeSelectEvent?.path?.repo_path === change.path.repo_path} />
                        {#if $changeSelectEvent?.path?.repo_path === change.path.repo_path}
                            <div class="change" style="--lines: {minLines(change)}" tabindex="-1">
                                {#each change.hunks as hunk}
                                    <div class="hunk">
                                        <HunkObject header={singleton ? newest : null} path={change.path} {hunk} />
                                    </div>
                                    <pre class="diff">{#each hunk.lines.lines as line}<span class={lineColour(line)}
                                                ><span class="prefix">{line.slice(0, 1)}</span>{line.slice(1)}</span
                                            >{/each}</pre>
                                {/each}
                            </div>
                        {/if}
                    {/each}
                </div>
            </ListWidget>
        {:else}
            <div class="move-commands">
                <span class="changes-label">Changes: <span class="stat">(empty)</span></span>
            </div>
        {/if}
    </div>
</Pane>

<style>
    .header {
        display: grid;
        grid-template-columns: minmax(0, 1fr) auto;
        align-items: center;
        text-wrap: nowrap;
        font-weight: normal;
    }

    .title {
        overflow: hidden;
        text-overflow: ellipsis;
        white-space: nowrap;
    }

    /* the header may be click-through, but selection needs a click target */
    .title :global(.selectable) {
        pointer-events: auto;
    }

    .checkout-commands {
        height: 30px;
        padding: 0 3px;
        display: flex;
        align-items: center;
        justify-content: end;
        gap: 6px;
    }

    .body {
        height: 100%;
        overflow: hidden;
        display: flex;
        flex-direction: column;
        margin: 0 -6px -3px -6px;
        padding: 0 6px 3px 6px;
        gap: 0;
    }

    .description {
        resize: vertical;
        min-height: 90px;
        max-height: 60%;
        overflow: auto;
        flex-shrink: 0;
        /* monospace so the ruler's ch offset lines up with characters */
        font-family: var(--stack-code);
        /* content-box origin keeps the ruler aligned when focus swaps padding for border */
        background-origin: content-box;
        background-image: linear-gradient(
            to right,
            transparent var(--wrap),
            var(--ctp-surface1) var(--wrap),
            var(--ctp-surface1) calc(var(--wrap) + 1px),
            transparent calc(var(--wrap) + 1px)
        );
    }

    .description-list {
        min-height: 90px;
        overflow: auto;
        pointer-events: auto;

        border: 1px solid transparent;
        border-radius: 4px;
        padding: 1px;

        white-space: pre-wrap;
        user-select: text;

        color: var(--ctp-subtext0);
    }

    .description-row {
        white-space: pre-wrap;
    }

    .description-divider {
        border: none;
        border-top: 1px dashed var(--ctp-overlay0);
        margin: 4px 1px;
    }

    .signature-commands {
        height: 30px;
        width: 100%;
        display: grid;
        grid-template-columns: 63px auto auto auto 1fr auto;
        align-items: center;
        gap: 6px;
        padding: 0 3px;
        flex-shrink: 0;
    }

    .parents {
        border-top: 1px solid var(--ctp-overlay0);
        padding: 0 3px;
    }

    .parent {
        display: grid;
        grid-template-columns: 63px 1fr;
        align-items: baseline;
        gap: 6px;
    }

    .move-commands {
        border-top: 1px solid var(--ctp-overlay0);
        height: 30px;
        min-height: 30px;
        width: 100%;
        padding: 0 3px;
        display: grid;
        grid-template-columns: 1fr auto auto;
        align-items: center;
        gap: 6px;
    }

    .move-commands > :global(button) {
        margin-top: -1px;
    }

    .changes-label {
        overflow: hidden;
        text-overflow: ellipsis;
        white-space: nowrap;
    }

    .stat {
        color: var(--ctp-subtext0);
    }

    .changes {
        border-top: 1px solid var(--ctp-overlay0);
        display: flex;
        flex-direction: column;
        pointer-events: auto;
        overflow-x: hidden;
        overflow-y: auto;
        scrollbar-color: var(--ctp-text) var(--ctp-crust);
        flex: 1;
        min-height: 0;
    }

    .changes::-webkit-scrollbar {
        width: 6px;
    }

    .changes::-webkit-scrollbar-thumb {
        background-color: var(--ctp-text);
        border-radius: 6px;
    }

    .changes::-webkit-scrollbar-track {
        background-color: var(--ctp-crust);
    }

    .change {
        font-size: small;
        margin: 0;
        pointer-events: auto;
        overflow-x: auto;
        overflow-y: scroll;
        scrollbar-color: var(--ctp-text) var(--ctp-base);
        min-height: calc(var(--lines) * 1em);
    }

    .change::-webkit-scrollbar {
        width: 6px;
        height: 6px;
    }

    .change::-webkit-scrollbar-thumb {
        background-color: var(--ctp-text);
        border-radius: 6px;
    }

    .change::-webkit-scrollbar-track {
        background-color: var(--ctp-base);
    }

    .hunk {
        margin: 0;
        text-align: center;
        background: var(--ctp-mantle);
    }

    .diff {
        margin: 0;
        background: var(--ctp-base);
        user-select: text;
    }

    /* the +/-/space is a diff marker, not content - excluding it from selection keeps it out of copies */
    .diff .prefix {
        user-select: none;
    }

    .add {
        color: var(--ctp-green);
    }

    .remove {
        color: var(--ctp-red);
    }

    .target {
        color: black;
        background: var(--ctp-flamingo);
    }
</style>
