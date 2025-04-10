package types

// Room 代表一个房间的信息
type Room struct {
	ID        string `json:"id"`
	UserCount int    `json:"user_count"`
}
