package types

import "github.com/pion/webrtc/v4"

// Connection 代表 WebRTC 连接的信息
type Connection struct {
	PeerConnection *webrtc.PeerConnection // 使用 webrtc.PeerConnection 替代
	DataChannel    *webrtc.DataChannel    // 使用 webrtc.DataChannel 替代
	Target         string
}
