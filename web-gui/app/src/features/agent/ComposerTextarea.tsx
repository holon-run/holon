import { useId, useLayoutEffect, useRef, useState, type ClipboardEventHandler, type KeyboardEvent, type RefObject } from "react";
import { useTranslation } from "react-i18next";
import type { AgentSummary } from "../../runtime/types";

interface ComposerTextareaProps {
  ref: RefObject<HTMLTextAreaElement | null>;
  agents: AgentSummary[];
  value: string;
  placeholder: string;
  disabled: boolean;
  onChange: (value: string) => void;
  onPaste: ClipboardEventHandler<HTMLTextAreaElement>;
  onSend: () => void;
}

export function agentCompletionAt(value: string, end: number) {
  const before = value.slice(0, end);
  const match = /(?:^|[\s([{，。！？：、（\p{Script=Han}])@([\p{L}\p{M}\p{N}_.-]*)$/u.exec(before);
  if (!match) return null;
  // Don't offer completions inside Markdown code spans or fenced blocks.
  if ((before.match(/^[ \t]*(?:```|~~~)/gm)?.length ?? 0) % 2) return null;
  if ((before.slice(before.lastIndexOf("\n") + 1).match(/`+/g)?.length ?? 0) % 2) return null;
  const query = match[1];
  return { start: end - query.length - 1, end, query: query.toLowerCase() };
}

export function ComposerTextarea({ ref, agents, value, placeholder, disabled, onChange, onPaste, onSend }: ComposerTextareaProps) {
  const { t } = useTranslation();
  const listId = useId();
  const composing = useRef(false);
  const [completion, setCompletion] = useState<ReturnType<typeof agentCompletionAt>>(null);
  const [index, setIndex] = useState(0);
  const options = completion && !disabled ? agents.filter(({ id, name }) =>
    id.toLowerCase().includes(completion.query) || name?.toLowerCase().includes(completion.query),
  ) : [];
  const active = options[index] ? index : 0;
  const selected = useRef<HTMLDivElement>(null);

  useLayoutEffect(() => {
    selected.current?.scrollIntoView({ block: "nearest" });
  }, [active, completion, options[active]?.id]);

  function updateCompletion(input: HTMLTextAreaElement) {
    setCompletion(!composing.current && input.selectionStart === input.selectionEnd
      ? agentCompletionAt(input.value, input.selectionStart)
      : null);
    setIndex(0);
  }

  function accept(id: string) {
    const input = ref.current;
    if (!input || !completion || composing.current || input.disabled) return;
    setCompletion(null);
    if (input.selectionStart !== completion.end || input.selectionEnd !== completion.end) return;
    const after = input.value.slice(completion.end);
    // Include an existing horizontal space so the caret lands after it.
    const space = /^[\p{Zs}\t]/u.exec(after)?.[0] ?? "";
    const separator = space || (/^[\s\p{P}]/u.test(after) ? "" : " ");
    input.setRangeText(`@agent:${id}${separator}`, completion.start, completion.end + space.length, "end");
    onChange(input.value);
    input.focus();
  }

  function handleKeyDown(event: KeyboardEvent<HTMLTextAreaElement>) {
    if (composing.current || event.nativeEvent.isComposing || event.nativeEvent.keyCode === 229) return;
    if (options.length && !event.shiftKey && !event.altKey && !event.ctrlKey && !event.metaKey) {
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        setCompletion(null);
        return;
      }
      if (event.key === "ArrowDown" || event.key === "ArrowUp") {
        event.preventDefault();
        setIndex((active + (event.key === "ArrowDown" ? 1 : -1) + options.length) % options.length);
        return;
      }
      if (event.key === "Enter" || event.key === "Tab") {
        event.preventDefault();
        accept(options[active].id);
        return;
      }
    }
    if (event.key === "Enter" && !event.shiftKey) {
      event.preventDefault();
      onSend();
    }
  }

  return (
    <>
      {options.length > 0 && (
        <div className="composer-agents" id={listId} role="listbox" aria-label={t("dashboard.agents")}
          onMouseDown={(event) => event.preventDefault()}>
          {options.map(({ id, name }, i) => (
            <div key={id} id={`${listId}-${i}`} role="option" aria-selected={i === active}
              ref={i === active ? selected : undefined} onClick={() => accept(id)}>
              <strong>{id}</strong>
              {name && name !== id && <span>{name}</span>}
            </div>
          ))}
        </div>
      )}
      <textarea
        ref={ref}
        rows={1}
        placeholder={placeholder}
        value={value}
        disabled={disabled}
        aria-autocomplete="list"
        aria-controls={options.length ? listId : undefined}
        aria-activedescendant={options.length ? `${listId}-${active}` : undefined}
        onChange={({ currentTarget }) => {
          onChange(currentTarget.value);
          updateCompletion(currentTarget);
        }}
        onSelect={({ currentTarget }) => {
          if (completion && (currentTarget.selectionStart !== completion.end || currentTarget.selectionEnd !== completion.end)) {
            setCompletion(null);
          }
        }}
        onBlur={() => setCompletion(null)}
        onCompositionStart={() => {
          composing.current = true;
          setCompletion(null);
        }}
        onCompositionEnd={({ currentTarget }) => {
          composing.current = false;
          updateCompletion(currentTarget);
        }}
        onKeyDown={handleKeyDown}
        onPaste={onPaste}
      />
    </>
  );
}
