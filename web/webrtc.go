package web

import (
	"encoding/json"
	"fmt"
	"github.com/gorilla/websocket"
	"github.com/pion/webrtc/v4"
	"lightning/types"
	"sync"
)

var Connections = sync.Map{} // to store active connections

// SetupDataChannelListeners sets up the event listeners for the data channel
func SetupDataChannelListeners(connection *types.Connection) {
	if connection.DataChannel == nil {
		//logger.Log.Warn("Data channel is nil")
		return
	}

	// Data channel opened event
	connection.DataChannel.OnOpen(func() {
		//logger.Log.Info("Data channel opened",
		//	zap.String("target", connection.Target))

		// Send ReadyForOffer message if the instance is a receiver
		payload := WebRtcMessage{
			"userId": Identity.ID, // 假设 identity 是全局变量
			"type":   types.ReadyForOffer,
		}
		msgData, err := json.Marshal(payload)
		if err != nil {
			//logger.Log.Error("Failed to marshal payload", zap.Error(err))
			return
		}
		err = connection.DataChannel.SendText(string(msgData))
		if err != nil {
			//logger.Log.Error("Failed to send ReadyForOffer message", zap.Error(err))
			return
		}
	})

	// Data channel closed event
	connection.DataChannel.OnClose(func() {
		//logger.Log.Info("Data channel closed",
		//	zap.String("target", connection.Target))
	})

	// Data channel message event
	connection.DataChannel.OnMessage(func(event webrtc.DataChannelMessage) {
		//logger.Log.Info("Data channel message received",
		//	zap.String("message", string(event.Data)))

		// Process text-based messages
		var data WebRtcMessage
		if err := json.Unmarshal(event.Data, &data); err != nil {
			//logger.Log.Error("Failed to unmarshal data", zap.Error(err))
			return
		}
		var fileoffer = types.FileOffer{
			ID: Identity.ID,
		}
		// Handle different FileOffer types
		switch data["type"].(string) {
		case "ACCEPT_OFFER":
			SendFile(fileoffer, connection)
		case "DenyOffer":
			//logger.Log.Info("The offer was denied")
		case "RequestNextFile":
			//logger.Log.Info("Requesting next file")
			SendFile(fileoffer, connection)
		case "READY_FOR_OFFER":
			CreateFilesOffer(data["userId"].(string))
		}
	})
}

// SetupPeerConnectionListeners 设置对等连接的监听器
func SetupPeerConnectionListeners(connection *types.Connection, socket *websocket.Conn) {
	// 设置 ICE 候选者监听
	connection.PeerConnection.OnICECandidate(func(candidate *webrtc.ICECandidate) {
		if candidate == nil {
			return
		}

		// 将 ICE 候选者信息打包成消息
		payload := WebRtcMessage{
			"roomId":    Room.ID,
			"candidate": candidate.ToJSON(),
			"from":      Identity.ID, // 使用 Load() 获取身份 ID
			"to":        connection.Target,
		}

		// 发送 ICE 候选者消息
		SendMessage(socket, "ICE_CANDIDATE", payload)
	})

	// 设置 ICE 连接状态变化监听
	connection.PeerConnection.OnICEConnectionStateChange(func(state webrtc.ICEConnectionState) {
		//logger.Log.Info("ICE Connection State Change", zap.String("state", state.String()))

		if state == webrtc.ICEConnectionStateDisconnected {
			//logger.Log.Warn("ICE connection disconnected")
			// 这里可以添加处理断开连接的逻辑
		} else if state == webrtc.ICEConnectionStateFailed {
			//logger.Log.Error("ICE connection failed")
			// 这里可以添加处理失败的逻辑
		}
	})

	// 设置数据通道监听
	connection.PeerConnection.OnDataChannel(func(channel *webrtc.DataChannel) {
		connection.DataChannel = channel
		SetupDataChannelListeners(connection) // 设置数据通道的监听器
	})
}

// 创建 WebRTC Offer
func CreateRtcOffer(socket *websocket.Conn, target string) {
	if _, exists := Connections.Load(target); exists {
		//logger.Log.Info("Connection already exists",
		//	zap.String("target", target))
		return
	}

	// 创建新的 RTCPeerConnection，使用 Google 的 STUN 服务器
	config := webrtc.Configuration{
		ICEServers: []webrtc.ICEServer{
			{
				URLs: []string{"stun:stun.l.google.com:19302"},
			},
			{
				URLs:       []string{"turn:2.liif.cc:3478"}, // TURN 服务器地址
				Username:   "admin",                         // TURN 服务器的用户名
				Credential: "ABCabc159835.",                 // TURN 服务器的密码
			},
		},
	}

	// 创建 WebRTC peer connection
	peerConnection, err := webrtc.NewPeerConnection(config)
	if err != nil {
		//logger.Log.Error("Failed to create peer connection",
		//	zap.Error(err),
		//	zap.String("target", target))
		return
	}

	// 初始化 Connection
	connection := &types.Connection{
		PeerConnection: peerConnection,
		Target:         target,
	}

	// 添加到全局连接中
	Connections.Store(target, connection)

	// 创建 DataChannel
	dataChannel, err := peerConnection.CreateDataChannel("files", nil)
	if err != nil {
		//logger.Log.Error("Error creating data channel", zap.Error(err))
		return
	}
	connection.DataChannel = dataChannel

	// 设置 DataChannel 和 PeerConnection 监听事件
	SetupPeerConnectionListeners(connection, socket)
	SetupDataChannelListeners(connection)

	// 创建 Offer
	offer, err := peerConnection.CreateOffer(nil)
	if err != nil {
		//logger.Log.Error("Error creating offer", zap.Error(err))
		return
	}

	// 设置本地描述
	err = peerConnection.SetLocalDescription(offer)
	if err != nil {
		//logger.Log.Error("Error setting local description", zap.Error(err))
		return
	}

	// 准备发送的消息内容
	payload := WebRtcMessage{
		"roomId": Room.ID, // 假设 room 是一个全局变量，表示当前房间
		"offer":  offer,
		"from":   Identity.ID, // 假设 identity 是一个全局变量，表示当前用户
		"to":     target,
	}

	// 发送 WebRTC Offer 消息
	SendMessage(socket, "OFFER", payload)
}

// HandleRtcOffer handles incoming WebRTC offers
func HandleRtcOffer(socket *websocket.Conn, data map[string]interface{}) error {
	//logger.Log.Info("Handling offer", zap.Any("data", data))

	// Create a new PeerConnection
	peerConnection, err := webrtc.NewPeerConnection(webrtc.Configuration{
		ICEServers: []webrtc.ICEServer{
			{URLs: []string{"stun:stun.l.google.com:19302"}},
			{
				URLs:       []string{"turn:2.liif.cc:3478"}, // TURN 服务器地址
				Username:   "admin",                         // TURN 服务器的用户名
				Credential: "ABCabc159835.",                 // TURN 服务器的密码
			},
		},
	})
	if err != nil {
		return fmt.Errorf("failed to create peer connection: %w", err)
	}

	// Create a new Connection struct
	connection := &types.Connection{
		PeerConnection: peerConnection,
		Target:         data["from"].(string),
	}

	// Store the connection in a map
	Connections.Store(connection.Target, connection)

	// Setup peer connection listeners
	SetupPeerConnectionListeners(connection, socket)

	// Set remote description
	offerJSON, err := json.Marshal(data["offer"])
	if err != nil {
		return fmt.Errorf("failed to marshal offer: %w", err)
	}
	var offer webrtc.SessionDescription
	if err := json.Unmarshal(offerJSON, &offer); err != nil {
		return fmt.Errorf("failed to unmarshal offer: %w", err)
	}

	err = connection.PeerConnection.SetRemoteDescription(offer)
	if err != nil {
		return fmt.Errorf("failed to set remote description: %w", err)
	}

	// Create an answer
	answer, err := connection.PeerConnection.CreateAnswer(nil)
	if err != nil {
		return fmt.Errorf("failed to create answer: %w", err)
	}

	// Set local description with the created answer
	err = connection.PeerConnection.SetLocalDescription(answer)
	if err != nil {
		return fmt.Errorf("failed to set local description: %w", err)
	}

	// Prepare the payload to send back
	payload := WebRtcMessage{
		"roomId": Room.ID,     // Assuming room.ID is accessible
		"answer": answer,      // You may need to marshal this before sending
		"from":   Identity.ID, // Assuming identity.Load().ID is accessible
		"to":     connection.Target,
	}

	// Send the answer back through the WebSocket
	SendMessage(socket, "ANSWER", payload)

	return nil
}

// HandleRtcAnswer handles incoming WebRTC answer
func HandleRtcAnswer(data map[string]interface{}) error {
	payload := data["payload"].(map[string]interface{})
	answer := payload["answer"].(map[string]interface{})
	value, ok := Connections.Load(payload["from"])
	if !ok {
		return fmt.Errorf("connection not found")
	}
	connection := value.(*types.Connection)
	//logger.Log.Info("Received Answer", zap.String("sdp", answer["sdp"].(string)))
	// Create a webrtc.SessionDescription
	sdp := webrtc.SessionDescription{
		SDP:  answer["sdp"].(string),
		Type: webrtc.SDPTypeAnswer, // Since the type is "answer" in the message
	}

	return connection.PeerConnection.SetRemoteDescription(sdp)
}

// HandleIceCandidate handles incoming ICE candidates
// HandleIceCandidate handles incoming ICE candidates
func HandleIceCandidate(data map[string]interface{}) error {
	// 从 connections 中加载连接
	from, ok := data["payload"].(map[string]interface{})["from"]
	if !ok {
		return fmt.Errorf("missing 'from' field in payload")
	}

	value, ok := Connections.Load(from)
	if !ok {
		return fmt.Errorf("connection not found for %v", from)
	}

	connection, ok := value.(*types.Connection)
	if !ok {
		return fmt.Errorf("failed to assert connection type for %v", from)
	}

	// 解析 candidate 数据
	payload, ok := data["payload"].(map[string]interface{})
	if !ok {
		return fmt.Errorf("invalid payload format")
	}

	candidateData, ok := payload["candidate"].(map[string]interface{})
	if !ok {
		return fmt.Errorf("invalid candidate format")
	}

	// 检查 candidate 字段
	candidateStr, ok := candidateData["candidate"].(string)
	if !ok {
		return fmt.Errorf("invalid or missing 'candidate' field")
	}

	// 检查 sdpMid 字段
	var sdpMid *string
	if mid, ok := candidateData["sdpMid"].(string); ok {
		sdpMid = &mid
	}

	// 检查 sdpMLineIndex 字段
	var sdpMLineIndex *uint16
	if index, ok := candidateData["sdpMLineIndex"].(float64); ok {
		converted := uint16(index)
		sdpMLineIndex = &converted
	}

	// 创建 ICECandidateInit 结构
	candidate := webrtc.ICECandidateInit{
		Candidate:     candidateStr,
		SDPMid:        sdpMid,
		SDPMLineIndex: sdpMLineIndex,
	}

	//logger.Log.Info("Received ICE candidate", zap.Any("candidateData", candidateData))

	// 添加 ICE 候选者到 PeerConnection
	if err := connection.PeerConnection.AddICECandidate(candidate); err != nil {
		return fmt.Errorf("failed to add ICE candidate: %v", err)
	}

	return nil
}

// CloseWebRtcConnection closes a WebRTC connection
func CloseWebRtcConnection(target string) error {
	value, ok := Connections.Load(target)
	if !ok {
		return fmt.Errorf("connection not found")
	}
	connection := value.(*types.Connection)
	connection.PeerConnection.Close()
	connection.DataChannel.Close()
	Connections.Delete(target)
	//logger.Log.Info("WebRTC connection closed", zap.String("target", target))
	return nil
}

// CloseAllWebRtcConnections closes all WebRTC connections
func CloseAllWebRtcConnections() {
	Connections.Range(func(key, value interface{}) bool {
		connection := value.(*types.Connection)
		connection.PeerConnection.Close()
		connection.DataChannel.Close()
		Connections.Delete(key)
		//logger.Log.Info("Closed WebRTC connection", zap.Any("key", key))
		return true
	})
}
