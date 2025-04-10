package web

import (
	"encoding/json"
	"fmt"
	"github.com/gorilla/websocket"
	"go.uber.org/zap"
	"lightning/types"
	"log"
	"net/http"
)

type WebRtcMessage map[string]interface{}

var (
	Identity types.User
	Room     types.Room
	FilePath string
)

type WebsocketManager struct {
	socket            *websocket.Conn
	url               string
	isConnected       bool
	users             []types.User
	roomID            *string
	roomExists        bool
	downloadCancelled bool
}

func NewWebsocketManager(url string) *WebsocketManager {
	return &WebsocketManager{
		url: url,
	}
}

func (wm *WebsocketManager) Connect() error {
	header := http.Header{}
	header.Add("user-agent", "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/129.0.0.0 Safari/537.36")
	var err error
	wm.socket, _, err = websocket.DefaultDialer.Dial(wm.url, header)
	if err != nil {
		CloseAllWebRtcConnections()
		return err
	}
	wm.isConnected = true
	log.Println("Connected to websocket server", wm.url)

	go wm.listen()
	return nil
}

func (wm *WebsocketManager) listen() {
	defer wm.close()

	for {
		_, message, err := wm.socket.ReadMessage()
		if err != nil {
			//logger.Log.Error("Error reading message", zap.Error(err))
			break
		}
		var data WebRtcMessage
		if err := json.Unmarshal(message, &data); err != nil {
			//logger.Log.Error("Error unmarshaling message", zap.Error(err))
			continue
		}
		wm.handleMessage(data)
	}
}

func (wm *WebsocketManager) handleMessage(data WebRtcMessage) {
	msgType, ok := data["type"].(string)
	//logger.Log.Info("Received message", zap.String("type", msgType))
	if !ok {
		//logger.Log.Warn("Invalid message type")
		return
	}

	switch msgType {
	case "IDENTITY":
		wm.handleIdentity(data)
	case "ROOM_CREATED":
		wm.handleRoomCreated(data)
	case "ROOM_EXISTS":
		wm.handleRoomExists(data)
	case "ROOM_JOINED":
		wm.handleRoomJoined(data)
	case "USER_JOINED":
		wm.handleUserJoined(data)
	case "USER_LEFT":
		wm.handleUserLeft(data)
	case "OFFER", "ANSWER", "ICE_CANDIDATE":
		wm.handleRtcMessage(msgType, data)
	default:
		log.Println("Unknown message type", zap.String("type", msgType))
	}
}

func (wm *WebsocketManager) handleIdentity(data WebRtcMessage) {
	if id, ok := data["user"].(map[string]interface{}); ok {
		Identity = types.User{
			ID:         id["id"].(string),
			DeviceName: id["device_name"].(string),
		}
	}
	if wm.roomID != nil {
		wm.sendRoomExists(*wm.roomID)
	} else {
		wm.sendRequestRoom()
	}
}

func (wm *WebsocketManager) handleRoomCreated(data WebRtcMessage) {
	roomData := data["room"].(map[string]interface{})
	Room = types.Room{
		ID:        roomData["id"].(string),
		UserCount: int(roomData["user_count"].(float64)),
	}
	wm.roomID = &Room.ID
	wm.isConnected = true
	wm.users = []types.User{}
	fmt.Println("URL: https://sendfa.st/r/" + Room.ID)
}

func (wm *WebsocketManager) handleRoomExists(data WebRtcMessage) {
	if exists, ok := data["exists"].(bool); ok && !exists {
		wm.roomExists = false
	} else {
		roomID := data["roomId"].(string)
		wm.roomID = &roomID
		wm.sendJoinRoom(roomID)
	}
}

func (wm *WebsocketManager) handleRoomJoined(data WebRtcMessage) {
	wm.isConnected = true
	wm.roomExists = true
	roomData := data["room"].(map[string]interface{})
	Room = types.Room{
		ID:        roomData["id"].(string),
		UserCount: int(roomData["user_count"].(float64)),
	}
	for _, user := range data["users"].([]interface{}) {
		u := user.(map[string]interface{})
		if u["id"] == Identity.ID {
			continue
		}
		wm.users = append(wm.users, types.User{
			ID:         u["id"].(string),
			DeviceName: u["device_name"].(string),
		})
	}
}

func (wm *WebsocketManager) handleUserJoined(data WebRtcMessage) {
	newUser := data["user"].(map[string]interface{})
	wm.users = append(wm.users, types.User{
		ID:         newUser["id"].(string),
		DeviceName: newUser["device_name"].(string),
	})
	//log.Info("User joined", zap.String("userID", newUser["id"].(string)))
	CreateRtcOffer(wm.socket, newUser["id"].(string))
}

func (wm *WebsocketManager) handleUserLeft(data WebRtcMessage) {
	userID := data["user"].(map[string]interface{})["id"].(string)
	CloseWebRtcConnection(userID)
	for i, user := range wm.users {
		if user.ID == userID {
			wm.users = append(wm.users[:i], wm.users[i+1:]...)
			break
		}
	}
	//logger.Log.Info("User left", zap.String("userID", userID))
}

func (wm *WebsocketManager) handleRtcMessage(msgType string, data WebRtcMessage) {
	switch msgType {
	case "OFFER":
		HandleRtcOffer(wm.socket, data)
	case "ANSWER":
		HandleRtcAnswer(data)
	case "ICE_CANDIDATE":
		HandleIceCandidate(data)
	}
}

func (wm *WebsocketManager) sendRequestRoom() {
	if wm.socket == nil {
		return
	}
	wm.sendMessage("REQUEST_ROOM", nil)
}

func (wm *WebsocketManager) sendRoomExists(roomID string) {
	wm.sendMessage("ROOM_EXISTS", map[string]interface{}{"roomId": roomID})
}

func (wm *WebsocketManager) sendJoinRoom(roomID string) {
	wm.sendMessage("JOIN_ROOM", map[string]interface{}{"roomId": roomID})
}

func (wm *WebsocketManager) sendMessage(msgType string, payload interface{}) {
	if wm.socket == nil {
		return
	}
	msg := WebRtcMessage{"type": msgType, "payload": payload}
	if err := wm.socket.WriteJSON(msg); err != nil {
		//logger.Log.Error("Error sending message", zap.String("type", msgType), zap.Error(err))
	}
}

func SendMessage(socket *websocket.Conn, msgType string, payload interface{}) {
	if socket == nil {
		return
	}

	// 使用 map[string]interface{} 代替结构体
	message := map[string]interface{}{
		"type":    msgType,
		"payload": payload,
	}

	// 序列化为 JSON
	jsonMessage, err := json.Marshal(message)
	if err != nil {
		//logger.Log.Error("Error marshaling message", zap.Error(err))
		return
	}

	// 发送 JSON 消息
	err = socket.WriteMessage(websocket.TextMessage, jsonMessage)
	if err != nil {
		//logger.Log.Error("Error sending message", zap.Error(err))
	}
}

func (wm *WebsocketManager) close() {
	if wm.socket != nil {
		wm.socket.Close()
	}
	wm.roomID = nil
	wm.isConnected = false
	wm.users = []types.User{}
	//logger.Log.Info("WebSocket connection closed")
}

// Main function
func mains() {
	manager := NewWebsocketManager("wss://sendfast.0xlaurens.com/api/websocket")
	if err := manager.Connect(); err != nil {
		//logger.Log.Fatal("Could not connect", zap.Error(err))
	}
	select {} // Keep the program running
}
