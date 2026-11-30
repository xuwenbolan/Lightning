// Activity's request and send rows are the ones the request bar and the sending strip use
// (design-w2 3.3 / 4.4); they carry what Activity's keyboard list relies on
// (`data-activity-row`, `data-offer-id`, a Tab stop, ↩ accept and ⌘⌫ ignore on a request).
export { IgnoredRequests, RequestRow } from "@/components/requests/RequestRow";
export { OutgoingRow, type RowPeer } from "@/components/requests/OutgoingRow";
