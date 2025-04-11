package main

import (
	"github.com/blang/semver"
	"github.com/rhysd/go-github-selfupdate/selfupdate"
	"go.uber.org/zap"
	"lightning/logger"
	"lightning/web"
	"log"
	"os"
	"os/signal"
	"syscall"
)

// var sourcePath = "C:/Users/George/Downloads/Game Design.pdf"
const version = "0.0.2" // Default value for development builds

func doSelfUpdate() {
	v := semver.MustParse(version)
	latest, err := selfupdate.UpdateSelf(v, "xuwenbolan/Lightning-Releases")
	if err != nil {
		logger.Log.Error("Binary update failed:", zap.Error(err))
		return
	}
	if latest.Version.Equals(v) {
		// latest version is the same as current version. It means current binary is up to date.
		logger.Log.Debug("Current binary is the latest version", zap.String("version", version))
	} else {
		logger.Log.Info("Successfully updated to version", zap.String("latest version", latest.Version.String()))
	}
}

func main() {

	// 初始化日志
	logger.Init()
	defer logger.Sync()

	//检查命令行参数是否正确
	if len(os.Args) != 2 {
		log.Println("Usage: Lighting.exe <file or directory path>")
		return
	}

	doSelfUpdate()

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
