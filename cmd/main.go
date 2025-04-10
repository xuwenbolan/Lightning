package main

import (
	"lightning/web"
	"log"
	"os"
)

var sourcePath = "C:/Users/George/Downloads/Game Design.pdf"

func main() {
	// 初始化日志
	logFile, err := os.OpenFile("Lightning.log", os.O_APPEND|os.O_CREATE|os.O_WRONLY, 0666)
	if err != nil {
		// 如果连日志文件都打不开，这里可能需要 panic 或者 log.Fatal
		log.Fatalf("无法打开日志文件: %v", err)
	}
	defer logFile.Close() // 确保程序退出时关闭文件

	// 设置日志输出到文件
	log.SetOutput(logFile)

	// 检查命令行参数是否正确
	//if len(os.Args) != 2 {
	//	log.Println("Usage: Lighting.exe <file or directory path>")
	//	return
	//}

	//获取文件或文件夹路径
	//var sourcePath = os.Args[1]

	if sourcePath == "" {
		return
	}

	web.FilePath = sourcePath

	wm := web.NewWebsocketManager("wss://sendfast.0xlaurens.com/api/websocket")
	if err := wm.Connect(); err != nil {
		log.Fatal("Could not connect to websocket")
	}

	select {}
	//web.CloseAllWebRtcConnections()
}
