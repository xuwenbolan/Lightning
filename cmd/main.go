package main

import (
	"go.uber.org/zap"
	"lightning/logger"
	"lightning/web"
	"log"
	"os"
	"os/signal"
	"syscall"
)

//var sourcePath = "C:/Users/George/Downloads/Game Design.pdf"

func main() {
	// 初始化日志
	logger.Init()
	defer logger.Sync()

	//检查命令行参数是否正确
	if len(os.Args) != 2 {
		log.Println("Usage: Lighting.exe <file or directory path>")
		return
	}

	//获取文件或文件夹路径
	var sourcePath = os.Args[1]

	web.FilePath = sourcePath

	wm := web.NewWebsocketManager("wss://sendfast.0xlaurens.com/api/websocket")
	if err := wm.Connect(); err != nil {
		logger.Log.Fatal("Could not connect to websocket",
			zap.Error(err))
	}

	// 优雅退出
	sigChan := make(chan os.Signal, 1)
	signal.Notify(sigChan, syscall.SIGINT, syscall.SIGTERM)
	<-sigChan

	web.CloseAllWebRtcConnections()
}
