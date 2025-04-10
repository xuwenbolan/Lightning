package types

import (
	"encoding/json"
	"github.com/google/uuid"
)

// Message
// A struct for containing messages sent by the user
type Message struct {
	Type    string          `json:"type"`
	Payload json.RawMessage `json:"payload"`
}

type RoomIdPayload struct {
	RoomID uuid.UUID `json:"roomId"`
}
