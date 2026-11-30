import React, { useEffect, useLayoutEffect, useRef, useState } from "react";
import { ChevronRight, Laptop, Monitor, Plus, Search, UserPlus } from "lucide-react";
import { Avatar } from "@/components/ui/Avatar";
import { IconButton, SearchField, StatusDot } from "@/components/ui/primitives";
import { fmt, type Dictionary } from "@/lib/i18n";
import { typeAhead, type StatusLine } from "@/lib/people";
import { platformIcon } from "@/lib/present";
import type { Contact, TrustedDevice } from "@/lib/tauri";
import { isImeEnter, isMod } from "@/lib/utils";
import { sameSelection, type PeopleSelection } from "./view";

/** One row of the list, ready to render. */
export interface ListRow {
  key: string;
  selection: PeopleSelection;
  /** The name as shown (with " · Windows" when two rows share a name). */
  label: string;
  status: StatusLine;
  /** `data-drop-target` when files can be dropped on the row. */
  dropTarget?: string;
  device?: TrustedDevice;
  contact?: Contact;
  /** Row of This Device. */
  self?: boolean;
}

export interface ListSections {
  self: ListRow;
  devices: ListRow[];
  people: ListRow[];
  suggested: ListRow[];
  blocked: ListRow[];
}

/** The list stops here unless "Show All" was pressed (or a search is on). */
const SUGGESTED_SHOWN = 20;
/** The search field appears once the list is longer than this. */
const SEARCH_FROM = 8;

/**
 * The list of the split view: This Device, My Devices, People, Suggested and Blocked under
 * headings. One Tab stop: the arrow keys, Home / End and typed letters move the selection.
 */
export function PeopleList({
  t,
  platform,
  sections,
  query,
  onQuery,
  selection,
  onSelect,
  dropHover,
  loading,
  searchRef,
  onEnter,
  onRemoveSuggestion,
  onRename,
  onAddSuggestion,
}: {
  t: Dictionary;
  platform: string;
  sections: ListSections;
  query: string;
  onQuery: (q: string) => void;
  selection: PeopleSelection;
  onSelect: (selection: PeopleSelection, focus?: boolean) => void;
  dropHover: string | null | undefined;
  /** The first lists are not back yet (after 300 ms): skeleton rows. */
  loading: boolean;
  searchRef: React.RefObject<HTMLInputElement | null>;
  /** ↩ on a row: the detail's main control takes focus. */
  onEnter: () => void;
  onRemoveSuggestion: (contact: Contact) => void;
  onRename: (contact: Contact) => void;
  onAddSuggestion: (contact: Contact) => void;
}) {
  const nav = useRef<HTMLElement>(null);
  const [allSuggested, setAllSuggested] = useState(false);
  const [blockedOpen, setBlockedOpen] = useState(false);
  const typed = useRef({ text: "", time: 0 });
  const searching = query.trim() !== "";

  const total =
    1 +
    sections.devices.length +
    sections.people.length +
    sections.suggested.length +
    sections.blocked.length;
  const showSearch = total > SEARCH_FROM || searching;
  const suggestedShown =
    allSuggested || searching ? sections.suggested : sections.suggested.slice(0, SUGGESTED_SHOWN);
  const blockedShown = blockedOpen || searching;
  const visible: ListRow[] = [
    ...(searching ? [] : [sections.self]),
    ...sections.devices,
    ...sections.people,
    ...suggestedShown,
    ...(blockedShown ? sections.blocked : []),
  ];
  const nothingMatches = searching && visible.length === 0;
  const emptyPeopleRow = sections.people.length === 0 && !searching;
  const selectedVisible =
    visible.some((row) => sameSelection(row.selection, selection)) ||
    (emptyPeopleRow && selection.kind === "people-empty");

  // A selection made elsewhere (a sheet that added someone, a removal) takes focus along.
  const focusRequested = selection.focus;
  useLayoutEffect(() => {
    if (!focusRequested) return;
    nav.current?.querySelector<HTMLElement>('[aria-current="true"]')?.focus();
  }, [selection, focusRequested]);

  // The disclosure opens by itself when the blocked person chosen is inside it.
  useEffect(() => {
    if (selection.kind !== "person") return;
    if (sections.blocked.some((row) => sameSelection(row.selection, selection)))
      setBlockedOpen(true);
    const i = sections.suggested.findIndex((row) => sameSelection(row.selection, selection));
    if (i >= SUGGESTED_SHOWN) setAllSuggested(true);
  }, [selection, sections.blocked, sections.suggested]);

  function rovers(): HTMLElement[] {
    return [...(nav.current?.querySelectorAll<HTMLElement>("[data-rove]") ?? [])];
  }

  function moveTo(el: HTMLElement | undefined) {
    if (!el) return;
    el.focus();
    const key = el.dataset.row;
    const row = key ? visible.find((r) => r.key === key) : undefined;
    if (row) onSelect(row.selection);
  }

  function onKeyDown(e: React.KeyboardEvent) {
    if (e.target instanceof HTMLInputElement) return;
    const list = rovers();
    const i = list.indexOf(document.activeElement as HTMLElement);
    const row = visible.find(
      (r) => r.key === (document.activeElement as HTMLElement)?.dataset?.row,
    );
    if (e.key === "ArrowDown") {
      e.preventDefault();
      moveTo(list[Math.min(list.length - 1, i + 1)]);
    } else if (e.key === "ArrowUp") {
      e.preventDefault();
      moveTo(list[Math.max(0, i - 1)]);
    } else if (e.key === "Home") {
      e.preventDefault();
      moveTo(list[0]);
    } else if (e.key === "End") {
      e.preventDefault();
      moveTo(list[list.length - 1]);
    } else if (e.key === "Enter" && row && !isImeEnter(e)) {
      e.preventDefault();
      onEnter();
    } else if (
      (e.key === "Delete" || e.key === "Backspace") &&
      row?.contact?.state === "suggested"
    ) {
      // A suggestion comes back by itself with the next transfer, so this asks nothing.
      e.preventDefault();
      onRemoveSuggestion(row.contact);
    } else if (e.key === "F2" && row?.contact?.state === "accepted") {
      e.preventDefault();
      onRename(row.contact);
    } else if (e.key.length === 1 && !isMod(e) && !e.altKey && e.key !== " ") {
      const now = Date.now();
      typed.current =
        now - typed.current.time < 700
          ? { text: typed.current.text + e.key, time: now }
          : { text: e.key, time: now };
      const labels = visible.map((r) => r.label);
      const from = Math.max(
        0,
        visible.findIndex((r) => sameSelection(r.selection, selection)),
      );
      // A single letter looks from the next row on, so pressing it again steps through.
      const start = typed.current.text.length === 1 ? from + 1 : from;
      const hit = typeAhead(labels, start, typed.current.text);
      if (hit >= 0) {
        e.preventDefault();
        const target = list.find((el) => el.dataset.row === visible[hit].key);
        moveTo(target);
      }
    }
  }

  const SelfIcon = platform === "macos" ? Laptop : Monitor;
  const renderRow = (row: ListRow, index: number) => {
    const selected = sameSelection(row.selection, selection);
    // The selected row is the list's Tab stop; without one, the first row is.
    const tabStop = selected || (!selectedVisible && index === 0);
    const contact = row.contact;
    const Icon = row.self ? SelfIcon : row.device ? platformIcon(row.device.platform) : null;
    return (
      <div key={row.key} className="lt-people-row">
        <button
          type="button"
          data-rove
          data-row={row.key}
          tabIndex={tabStop ? 0 : -1}
          aria-current={selected ? "true" : undefined}
          aria-label={`${row.label}${t.listSeparator}${row.status.text}`}
          title={row.label}
          className="lt-list-item"
          data-blocked={contact?.state === "blocked" || undefined}
          data-drop-target={row.dropTarget}
          data-drop={(row.dropTarget && dropHover === row.dropTarget) || undefined}
          onClick={() => onSelect(row.selection)}
        >
          {Icon ? (
            <Icon strokeWidth={1.6} aria-hidden />
          ) : (
            <Avatar name={contact?.name ?? row.label} size={24} />
          )}
          <span className="lt-list-item-main">
            <span className="lt-truncate lt-people-name">{row.label}</span>
            <span className="lt-list-item-sub">
              {row.status.tone !== "none" && <StatusDot tone={row.status.tone} />}
              <span className="lt-truncate" data-emphasis={row.status.emphasis}>
                {row.status.text}
              </span>
            </span>
          </span>
        </button>
        {contact?.state === "suggested" && (
          <IconButton
            className="lt-people-row-action"
            tabIndex={-1}
            aria-label={fmt(t.peopleAddNamed, { name: contact.name })}
            title={t.peopleAddToPeople}
            onClick={() => onAddSuggestion(contact)}
          >
            <Plus className="h-3.5 w-3.5" strokeWidth={2} />
          </IconButton>
        )}
      </div>
    );
  };

  let index = 0;
  const rows = (list: ListRow[]) => list.map((row) => renderRow(row, index++));

  return (
    <nav
      ref={nav}
      className="lt-split-list lt-people-list"
      aria-label={t.peopleListLabel}
      onKeyDown={onKeyDown}
    >
      {showSearch && (
        <SearchField
          ref={searchRef}
          className="lt-people-search"
          icon={<Search aria-hidden />}
          aria-label={t.peopleSearch}
          placeholder={t.peopleSearch}
          value={query}
          onChange={(e) => onQuery(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Escape") {
              e.preventDefault();
              e.stopPropagation();
              if (query) onQuery("");
              else rovers()[0]?.focus();
            } else if (e.key === "ArrowDown") {
              e.preventDefault();
              moveTo(rovers()[0]);
            }
          }}
        />
      )}

      {loading ? (
        <div className="lt-people-skeleton" aria-hidden>
          <span />
          <span />
          <span />
        </div>
      ) : nothingMatches ? (
        <p className="lt-split-list-note" role="status">
          {fmt(t.peopleNoMatch, { q: query.trim() })}
        </p>
      ) : (
        <>
          {!searching && (
            <>
              <h3 className="lt-caption">{t.thisDevice}</h3>
              {rows([sections.self])}
            </>
          )}

          {(sections.devices.length > 0 || !searching) && (
            <h3 className="lt-caption">{t.myDevices}</h3>
          )}
          {sections.devices.length === 0 && !searching && (
            <p className="lt-split-list-note">{t.peopleDevicesEmpty}</p>
          )}
          {rows(sections.devices)}

          {(sections.people.length > 0 || !searching) && (
            <h3 className="lt-caption">{t.peopleSection}</h3>
          )}
          {emptyPeopleRow && (
            <button
              type="button"
              data-rove
              tabIndex={selection.kind === "people-empty" ? 0 : -1}
              aria-current={selection.kind === "people-empty" ? "true" : undefined}
              className="lt-list-item lt-people-empty-row"
              onClick={() => onSelect({ kind: "people-empty" })}
            >
              <UserPlus strokeWidth={1.6} aria-hidden />
              <span className="lt-list-item-main lt-people-empty-note">{t.peopleListEmpty}</span>
            </button>
          )}
          {rows(sections.people)}

          {suggestedShown.length > 0 && <h3 className="lt-caption">{t.peopleSuggestedSection}</h3>}
          {rows(suggestedShown)}
          {!allSuggested && !searching && sections.suggested.length > SUGGESTED_SHOWN && (
            <button
              type="button"
              data-rove
              tabIndex={-1}
              className="lt-link lt-people-more"
              onClick={() => setAllSuggested(true)}
            >
              {fmt(t.peopleShowAll, { n: sections.suggested.length })}
            </button>
          )}

          {sections.blocked.length > 0 && !searching && (
            <button
              type="button"
              data-rove
              tabIndex={-1}
              className="lt-caption lt-people-disclosure"
              aria-expanded={blockedOpen}
              onClick={() => setBlockedOpen((open) => !open)}
            >
              <ChevronRight aria-hidden strokeWidth={2} />
              {fmt(t.peopleBlockedSection, { n: sections.blocked.length })}
            </button>
          )}
          {searching && sections.blocked.length > 0 && (
            <h3 className="lt-caption">
              {fmt(t.peopleBlockedSection, { n: sections.blocked.length })}
            </h3>
          )}
          {blockedShown && rows(sections.blocked)}
        </>
      )}
    </nav>
  );
}
