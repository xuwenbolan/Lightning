package web

import (
	"encoding/json"
	"fmt"
	"github.com/google/uuid"
	"lightning/types"
	"log"
	"mime"
	"net/http"
	"os"
	"path/filepath"
	"strings"
	"sync"
)

const (
	defaultChunkSize = 16384   // 16KiB
	bufferThreshold  = 1048576 // 1MB
)

var (
	incomingFileOffers = make([]types.FileOffer, 0)
	currentFileOffer   *types.FileOffer
	downloadFinished   = false
	fileOfferMu        sync.Mutex // 保护文件相关的共享变量
)

// requestNextFile 请求下一个文件
func requestNextFile(offer *types.FileOffer, connection *types.Connection) {
	if offer == nil || connection == nil {
		//log.Error("Invalid offer or connection")
		return
	}

	offer.Type = string(types.RequestNextFile)
	if connection.DataChannel == nil {
		//log.Error("Data channel is nil",
		//	zap.String("target", connection.Target))
		return
	}

	data, err := json.Marshal(offer)
	if err != nil {
		//logger.Log.Error("Failed to marshal next file request",
		//	zap.Error(err))
		return
	}

	if err := connection.DataChannel.Send(data); err != nil {
		//logger.Log.Error("Failed to send next file request",
		//	zap.Error(err))
	}
}

// fileToMessage 将文件信息转换为消息格式
func fileToMessage(filePath string) (*types.FileMessage, error) {
	file, err := os.Open(filePath)
	if err != nil {
		return nil, fmt.Errorf("failed to open file: %w", err)
	}
	defer file.Close()

	fileInfo, err := file.Stat()
	if err != nil {
		return nil, fmt.Errorf("failed to get file info: %w", err)
	}

	if fileInfo.IsDir() {
		return nil, fmt.Errorf("path points to a directory, not a file")
	}

	mimeType := getMimeType(filePath, file)

	message := &types.FileMessage{
		Name: fileInfo.Name(),
		//Size: fileInfo.Size(),
		Mime: mimeType,
	}

	//logger.Log.Debug("File message created",
	//	zap.String("name", message.Name),
	//	zap.Int64("size", message.Size),
	//	zap.String("mime", message.Mime))

	return message, nil
}

// getMimeType 获取文件的MIME类型
func getMimeType(filePath string, file *os.File) string {
	mimeType := mime.TypeByExtension(filepath.Ext(filePath))
	if mimeType == "" {
		buffer := make([]byte, 512)
		_, err := file.Read(buffer)
		if err != nil {
			//logger.Log.Warn("Failed to read file for MIME detection",
			//	zap.Error(err))
			return "application/octet-stream"
		}
		mimeType = http.DetectContentType(buffer)
		_, err = file.Seek(0, 0) // 重置文件指针
		if err != nil {
			//logger.Log.Warn("Failed to reset file pointer",
			//	zap.Error(err))
		}
	}
	return strings.Split(mimeType, ";")[0]
}

// SendFile 发送文件
func SendFile(fileOffer types.FileOffer, connection *types.Connection) {
	if connection == nil || connection.DataChannel == nil {
		//logger.Log.Error("No active data channel for sending file")
		return
	}

	fileStream, err := os.Open(FilePath)
	if err != nil {
		//logger.Log.Error("Failed to open file",
		//	zap.Error(err),
		//	zap.String("path", FilePath))
		return
	}
	defer fileStream.Close()

	//fileInfo, err := fileStream.Stat()
	if err != nil {
		//logger.Log.Error("Failed to get file info",
		//	zap.Error(err))
		return
	}
	//
	//logger.Log.Info("Starting file transfer",
	//	zap.String("file", FilePath),
	//	zap.Int64("size", fileInfo.Size()))

	buf := make([]byte, defaultChunkSize)
	totalSent := int64(0)

	for {
		n, err := fileStream.Read(buf)
		if err != nil {
			if err.Error() != "EOF" {
				//logger.Log.Error("Failed to read file",
				//	zap.Error(err))
			}
			break
		}
		if n == 0 {
			break
		}

		// 等待缓冲区清空
		for connection.DataChannel.BufferedAmount() > bufferThreshold {
			// 添加进度日志
			//logger.Log.Debug("Waiting for buffer to clear",
			//	zap.Uint64("buffered", connection.DataChannel.BufferedAmount()))
		}

		err = connection.DataChannel.Send(buf[:n])
		if err != nil {
			//logger.Log.Error("Failed to send file chunk",
			//	zap.Error(err))
			return
		}

		totalSent += int64(n)
		if totalSent%(1024*1024) == 0 { // 每传输1MB记录一次日志
			//logger.Log.Info("File transfer progress",
			//	zap.Int64("sent", totalSent),
			//	zap.Int64("total", fileInfo.Size()),
			//	zap.Float64("progress", float64(totalSent)/float64(fileInfo.Size())*100))
		}
	}

	//logger.Log.Info("File transfer completed",
	//	zap.String("file", FilePath),
	//	zap.Int64("totalSent", totalSent))

	fileOfferMu.Lock()
	defer fileOfferMu.Unlock()

	if fileOffer.CurrentFile >= len(fileOffer.Files)-1 {
		downloadFinished = true
		currentFileOffer = nil
		nextFileOffer()
	} else {
		fileOffer.CurrentFile++
		requestNextFile(&fileOffer, connection)
	}
}

// nextFileOffer 处理下一个文件传输请求
func nextFileOffer() {
	fileOfferMu.Lock()
	defer fileOfferMu.Unlock()

	if len(incomingFileOffers) > 0 {
		currentFileOffer = &incomingFileOffers[0]
		incomingFileOffers = incomingFileOffers[1:]
		//logger.Log.Info("Processing next file offer",
		//	zap.String("fileId", currentFileOffer.ID))
	} else {
		downloadFinished = true
		currentFileOffer = nil
		//logger.Log.Info("No more file offers to process")
	}
}

// CreateFilesOffer 创建并发送文件传输请求
func CreateFilesOffer(target string) {

	message, err := fileToMessage(FilePath)
	if err != nil {
		//logger.Log.Error("Failed to create file message",
		//	zap.Error(err))
		return
	}

	offer := types.FileOffer{
		ID:          uuid.New().String(),
		Type:        string(types.Offer),
		Files:       []types.FileMessage{*message},
		From:        Identity.ID,
		CurrentFile: 0,
		To:          target,
	}

	//logger.Log.Info("Creating file offer",
	//	zap.String("offerId", offer.ID),
	//	zap.String("target", target))

	conn, ok := getConnection(target)
	if !ok {
		//log.Error("Connection not found",
		//	zap.String("target", target))
		return
	}

	if conn.DataChannel != nil {
		if err = sendOffer(conn, offer); err != nil {
			//log.Error("Failed to send offer",
			//	zap.Error(err),
			//	zap.String("target", target))
		}
	}
}

// checkPathType 判断给定路径是文件还是文件夹
// 返回值: "file", "directory", "not_exist", or "error"
func checkPathType(path string) (string, error) {
	// 1. 获取文件/文件夹信息
	fileInfo, err := os.Stat(path)

	// 2. 处理错误
	if err != nil {
		// 检查错误类型是否为 "路径不存在"
		if os.IsNotExist(err) {
			log.Printf("Path '%s' does not exist.\n", path)
			return "not_exist", nil // 或者可以返回错误: fmt.Errorf("path not found: %s", path)
		}
		// 检查是否是权限错误
		if os.IsPermission(err) {
			log.Printf("Permission denied for path '%s'.\n", path)
			return "error", fmt.Errorf("permission denied for %s: %w", path, err)
		}
		// 其他类型的错误
		log.Printf("Error getting info for path '%s': %v\n", path, err)
		return "error", fmt.Errorf("failed to stat path %s: %w", path, err)
	}

	// 3. 判断类型
	if fileInfo.IsDir() {
		fmt.Printf("'%s' is a directory.\n", path)
		return "directory", nil
	} else {
		fmt.Printf("'%s' is a file.\n", path)
		return "file", nil
	}
}

// getConnection 获取连接
func getConnection(target string) (*types.Connection, bool) {
	value, ok := Connections.Load(target)
	if !ok {
		return nil, false
	}
	connection, ok := value.(*types.Connection)
	return connection, ok
}

// sendOffer 发送文件传输请求
func sendOffer(connection *types.Connection, offer types.FileOffer) error {
	msgData, err := json.Marshal(offer)
	if err != nil {
		return fmt.Errorf("failed to marshal offer: %w", err)
	}

	//logger.Log.Debug("Sending file offer",
	//	zap.String("offerId", offer.ID),
	//	zap.String("target", offer.To))

	return connection.DataChannel.SendText(string(msgData))
}
