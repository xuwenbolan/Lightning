package types

// FileOfferType 定义文件报价的类型

type FileOfferType string

const (
	Offer           FileOfferType = "OFFER"
	AcceptOffer     FileOfferType = "ACCEPT_OFFER"
	DenyOffer       FileOfferType = "DENY_OFFER"
	RequestNextFile FileOfferType = "REQUEST_NEXT_FILE"
	ReadyForOffer   FileOfferType = "READY_FOR_OFFER"
)

// FileOffer 代表一个文件传输的报价
type FileOffer struct {
	ID          string        `json:"id"`
	Type        string        `json:"type"`
	From        string        `json:"from"`
	To          string        `json:"to"`
	CurrentFile int           `json:"currentFile"`
	Files       []FileMessage `json:"files"`
}

// FileMessage 代表单个文件的信息
type FileMessage struct {
	Name    string `json:"name"`
	AccSize *int64 `json:"accSize,omitempty"` // 使用指针以允许为空
	Size    int64  `json:"size"`
	Mime    string `json:"mime"`
}

// FileProgress 代表文件传输进度的信息
type FileProgress struct {
	CurrentFile int   `json:"currentFile"`
	Size        int64 `json:"size"`
	Progress    int   `json:"progress"`
}

//type File struct {
//	Name string // 文件名
//	Size int64  // 文件大小
//	Type string // 文件 MIME 类型
//	//LastModified time.Time // 最后修改时间
//}
//
//type FileList []File
